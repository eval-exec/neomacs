#![cfg(unix)]
//! Paired GNU 31.1 / Neomacs TUI oracle rows for Option A (GNU single
//! representation of `quit_char`, `src/keyboard.c:3787-3836, 2794-2838`):
//!
//! 1. Busy main loop interrupted by a single `C-g`: interrupts once, never
//!    double-delivers `keyboard-quit` or prints `"Quit"` to `*Messages*`,
//!    and does not record the interrupted `C-g` in `recent-keys`.
//! 2. `C-g` in an active minibuffer: aborts cleanly once without leaking
//!    input into `*scratch*`, leaving the editor responsive.
//! 3. `C-g` with an active mark: runs `keyboard-quit` once, deactivates
//!    `mark-active`, and records `[7]` in `this-command-keys-vector` and
//!    `recent-keys`.
//! 4. `C-g` under `(let ((inhibit-quit t)) (read-event))`: arrives as `7`
//!    exactly once per press, clears `quit-flag`, records in `recent-keys`,
//!    and returns `(7 7 7)` across three presses without quitting.
//! 5. Rebound `(set-quit-char 17)` (`C-q`): plain `C-g` does not interrupt
//!    a busy loop and remains an ordinary key; `C-q` interrupts the loop
//!    without running `quoted-insert`.

use crate::support;

use neomacs_tui_tests::TuiSession;
use std::fs;
use std::time::Duration;
use support::{boot_pair, send_both_raw, write_shared_temp_file};

const READY_FILE: &str = "cg-oracle.ready";
const CAUGHT_FILE: &str = "cg-oracle.caught";
const RESULT_FILE: &str = "cg-oracle.result";

fn wait_for_file(gnu: &mut TuiSession, neo: &mut TuiSession, rel: &str, timeout: Duration) {
    let cap = neomacs_tui_tests::HangCap::new(timeout);
    loop {
        gnu.read(Duration::from_millis(50));
        neo.read(Duration::from_millis(50));
        let g = gnu.home_dir().join(rel).exists();
        let n = neo.home_dir().join(rel).exists();
        if g && n {
            return;
        }
        if cap.is_expired() {
            panic!(
                "timed out waiting for {rel} (gnu={g}, neo={n})\nGNU grid:\n{}\nNeo grid:\n{}",
                gnu.text_grid().join("\n"),
                neo.text_grid().join("\n"),
            );
        }
    }
}

fn read_pair_result(gnu: &TuiSession, neo: &TuiSession) -> (String, String) {
    (
        fs::read_to_string(gnu.home_dir().join(RESULT_FILE))
            .expect("GNU result file")
            .trim()
            .to_owned(),
        fs::read_to_string(neo.home_dir().join(RESULT_FILE))
            .expect("Neomacs result file")
            .trim()
            .to_owned(),
    )
}

#[test]
fn busy_main_cg_does_not_double_deliver_keyboard_quit() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-probe-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-probe-caught (expand-file-name "cg-oracle.caught" (getenv "HOME")))
(defvar cg-probe-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-probe-cmds nil)
(defvar cg-probe-busy 'unset)

(defun cg-probe-start ()
  (interactive)
  (setq cg-probe-cmds nil
        cg-probe-busy 'unset)
  (with-current-buffer "*scratch*"
    (erase-buffer))
  (with-current-buffer "*Messages*"
    (let ((inhibit-read-only t))
      (erase-buffer)))
  (add-hook 'post-command-hook
            (lambda ()
              (push (list this-command last-command-event) cg-probe-cmds)))
  (run-with-timer
   0.15 nil
   (lambda ()
     (let ((inhibit-quit nil)
           (wt0 (float-time))
           (n 0))
       (clear-this-command-keys t)
       (write-region "ready\n" nil cg-probe-ready nil 'silent)
       (setq cg-probe-busy
             (condition-case err
                 (progn
                   (while (< (- (float-time) wt0) 4.0)
                     (setq n (1+ n)))
                   (list 'finished n))
               (quit
                (list 'quit err
                      :rk-has-cg (and (seq-position (recent-keys) 7) t)
                      :qf quit-flag))))
       (write-region "caught\n" nil cg-probe-caught nil 'silent))))
  (run-with-timer
   1.4 nil
   (lambda ()
     (let ((quit-msg
            (with-current-buffer "*Messages*"
              (save-excursion
                (goto-char (point-min))
                (and (search-forward "Quit" nil t) t))))
           (inserted (with-current-buffer "*scratch*"
                       (buffer-substring-no-properties (point-min) (point-max)))))
       (write-region
        (format "%S\n"
                (list :busy cg-probe-busy
                      :cmds (nreverse cg-probe-cmds)
                      :quit-msg quit-msg
                      :inserted inserted))
        nil cg-probe-result nil 'silent)))))

(global-set-key (kbd "C-c b") #'cg-probe-start)
"#;

    let probe = write_shared_temp_file("cg-busy.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03b");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    // Single physical C-g while main is busy in the loop.
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    wait_for_file(&mut gnu, &mut neo, CAUGHT_FILE, Duration::from_secs(10));
    // Follow-up ordinary key to prove main stays alive and responsive.
    send_both_raw(&mut gnu, &mut neo, b"y");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "busy-main C-g must match GNU (no double-delivered keyboard-quit)"
    );
    assert!(
        gnu_res.contains(":quit-msg nil")
            && gnu_res.contains(":inserted \"y\"")
            && !gnu_res.contains("keyboard-quit"),
        "unexpected GNU busy-main baseline: {gnu_res}"
    );
}

#[test]
fn minibuffer_cg_aborts_once_and_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-mb-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-mb-caught (expand-file-name "cg-oracle.caught" (getenv "HOME")))
(defvar cg-mb-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-mb-outcome 'unset)
(defvar cg-mb-post-cmds nil)

(defun cg-mb-start ()
  (interactive)
  (with-current-buffer "*scratch*"
    (erase-buffer))
  (setq cg-mb-outcome 'unset
        cg-mb-post-cmds nil)
  (setq cg-mb-outcome
        (condition-case err
            (minibuffer-with-setup-hook
                (lambda ()
                  (write-region "ready\n" nil cg-mb-ready nil 'silent))
              (list 'ok (read-from-minibuffer "CG-MB: ")))
          (quit (list 'quit err :qf quit-flag :depth (minibuffer-depth)))))
  (add-hook 'post-command-hook
            (lambda ()
              (push (list this-command last-command-event) cg-mb-post-cmds)))
  (write-region "caught\n" nil cg-mb-caught nil 'silent)
  (run-with-timer
   0.6 nil
   (lambda ()
     (write-region
      (format "%S\n"
              (list :outcome cg-mb-outcome
                    :cmds (nreverse cg-mb-post-cmds)
                    :scratch (with-current-buffer "*scratch*"
                               (buffer-substring-no-properties (point-min) (point-max)))))
      nil cg-mb-result nil 'silent))))

(global-set-key (kbd "C-c m") #'cg-mb-start)
"#;

    let probe = write_shared_temp_file("cg-mb.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03m");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    let prompt_seen = |grid: &[String]| grid.iter().any(|row| row.contains("CG-MB: "));
    gnu.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    neo.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    send_both_raw(&mut gnu, &mut neo, b"abc");
    let abc_seen = |grid: &[String]| grid.iter().any(|row| row.contains("CG-MB: abc"));
    gnu.read_until(Duration::from_secs(6), abc_seen).require();
    neo.read_until(Duration::from_secs(6), abc_seen).require();
    // Single C-g aborts minibuffer cleanly.
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    wait_for_file(&mut gnu, &mut neo, CAUGHT_FILE, Duration::from_secs(10));
    send_both_raw(&mut gnu, &mut neo, b"y");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(neo_res, gnu_res, "minibuffer C-g must match GNU 31.1");
    assert!(
        gnu_res.contains("(minibuffer-quit)")
            && gnu_res.contains(":scratch \"y\"")
            && !gnu_res.contains("keyboard-quit"),
        "unexpected GNU minibuffer baseline: {gnu_res}"
    );
}

#[test]
fn active_mark_cg_deactivates_mark_once_and_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-mk-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-mk-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-mk-kq-count 0)
(defvar cg-mk-tck nil)
(defvar cg-mk-lie nil)

(defun cg-mk-start ()
  (interactive)
  (setq cg-mk-kq-count 0
        cg-mk-tck nil
        cg-mk-lie nil)
  (with-current-buffer "*scratch*"
    (erase-buffer)
    (insert "hello")
    (goto-char (point-min))
    (push-mark (point) t t)
    (forward-char 3))
  (advice-add 'keyboard-quit :before
              (lambda ()
                (setq cg-mk-kq-count (1+ cg-mk-kq-count)
                      cg-mk-tck (this-command-keys-vector)
                      cg-mk-lie last-input-event)))
  (run-with-timer
   0.05 nil
   (lambda ()
     (write-region "ready\n" nil cg-mk-ready nil 'silent)))
  (run-with-timer
   0.8 nil
   (lambda ()
     (write-region
      (format "%S\n"
              (list :kq-count cg-mk-kq-count
                    :tck cg-mk-tck
                    :lie cg-mk-lie
                    :mark-active (with-current-buffer "*scratch*" mark-active)
                    :rk-last (let ((rk (recent-keys)))
                               (and (> (length rk) 0) (aref rk (1- (length rk)))))
                    :scratch (with-current-buffer "*scratch*"
                               (buffer-substring-no-properties (point-min) (point-max)))))
      nil cg-mk-result nil 'silent))))

(global-set-key (kbd "C-c k") #'cg-mk-start)
"#;

    let probe = write_shared_temp_file("cg-mk.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03k");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(neo_res, gnu_res, "active-mark C-g must match GNU 31.1");
    assert!(
        gnu_res.contains(":kq-count 1")
            && gnu_res.contains(":tck [7]")
            && gnu_res.contains(":lie 7")
            && gnu_res.contains(":mark-active nil")
            && gnu_res.contains(":rk-last 7"),
        "unexpected GNU active-mark baseline: {gnu_res}"
    );
}

#[test]
fn inhibit_quit_read_event_receives_cg_once_and_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-iq-ready1 (expand-file-name "cg-oracle.ready1" (getenv "HOME")))
(defvar cg-iq-ready2 (expand-file-name "cg-oracle.ready2" (getenv "HOME")))
(defvar cg-iq-ready3 (expand-file-name "cg-oracle.ready3" (getenv "HOME")))
(defvar cg-iq-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-iq-kq-count 0)

(defun cg-iq-start ()
  (interactive)
  (setq cg-iq-kq-count 0)
  (advice-add 'keyboard-quit :before
              (lambda () (setq cg-iq-kq-count (1+ cg-iq-kq-count))))
  (run-with-timer
   0.1 nil
   (lambda ()
     (let ((inhibit-quit t))
       (write-region "ready1\n" nil cg-iq-ready1 nil 'silent)
       (let* ((e1 (read-event nil nil 3))
              (qf1 quit-flag)
              (_ (write-region "ready2\n" nil cg-iq-ready2 nil 'silent))
              (e2 (read-event nil nil 3))
              (qf2 quit-flag)
              (_ (write-region "ready3\n" nil cg-iq-ready3 nil 'silent))
              (e3 (read-event nil nil 3))
              (qf3 quit-flag)
              (extra (read-event nil nil 0.25))
              (rk (recent-keys))
              (tail (and (>= (length rk) 3)
                         (list (aref rk (- (length rk) 3))
                               (aref rk (- (length rk) 2))
                               (aref rk (- (length rk) 1))))))
         (write-region
          (format "%S\n"
                  (list :events (list e1 e2 e3)
                        :qfs (list qf1 qf2 qf3)
                        :extra extra
                        :lie last-input-event
                        :rk-tail tail
                        :kq-count cg-iq-kq-count))
          nil cg-iq-result nil 'silent))))))

(global-set-key (kbd "C-c i") #'cg-iq-start)
"#;

    let probe = write_shared_temp_file("cg-iq.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03i");
    for sentinel in ["cg-oracle.ready1", "cg-oracle.ready2", "cg-oracle.ready3"] {
        wait_for_file(&mut gnu, &mut neo, sentinel, Duration::from_secs(10));
        send_both_raw(&mut gnu, &mut neo, b"\x07");
    }
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "inhibit-quit read-event C-g must match GNU 31.1"
    );
    assert!(
        gnu_res.contains(":events (7 7 7)")
            && gnu_res.contains(":qfs (nil nil nil)")
            && gnu_res.contains(":extra nil")
            && gnu_res.contains(":lie 7")
            && gnu_res.contains(":rk-tail (7 7 7)")
            && gnu_res.contains(":kq-count 0"),
        "unexpected GNU inhibit-quit baseline: {gnu_res}"
    );
}

#[test]
fn rebound_set_quit_char_treats_cg_as_ordinary_key_and_new_char_as_quit() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-rq-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-rq-tick2 (expand-file-name "cg-oracle.tick2" (getenv "HOME")))
(defvar cg-rq-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-rq-busy 'unset)
(defvar cg-rq-cmds nil)

(defun cg-rq-start ()
  (interactive)
  (set-quit-char 17)
  (setq cg-rq-busy 'unset
        cg-rq-cmds nil)
  (add-hook 'post-command-hook
            (lambda ()
              (push (list this-command last-command-event) cg-rq-cmds)))
  (run-with-timer
   0.15 nil
   (lambda ()
     (let ((inhibit-quit nil)
           (wt0 (float-time))
           (tick2-sent nil)
           (n 0))
       (write-region "ready\n" nil cg-rq-ready nil 'silent)
       (setq cg-rq-busy
             (condition-case err
                 (progn
                   (while (< (- (float-time) wt0) 4.0)
                     (setq n (1+ n))
                     (when (and (not tick2-sent) (> (- (float-time) wt0) 0.3))
                       (setq tick2-sent t)
                       (write-region "tick2\n" nil cg-rq-tick2 nil 'silent)))
                   (list 'finished n))
               (quit
                (list 'quit err
                      :elapsed-over-250ms (> (- (float-time) wt0) 0.25)
                      :quit-char (nth 3 (current-input-mode)))))))))
  (run-with-timer
   1.5 nil
   (lambda ()
     (write-region
      (format "%S\n"
              (list :busy cg-rq-busy
                    :cmds (nreverse cg-rq-cmds)))
      nil cg-rq-result nil 'silent))))

(global-set-key (kbd "C-c q") #'cg-rq-start)
"#;

    let probe = write_shared_temp_file("cg-rq.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03q");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    // Send plain C-g (\x07): must NOT quit the busy loop!
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    // Wait until the loop itself proves it kept running past 300ms after C-g.
    wait_for_file(
        &mut gnu,
        &mut neo,
        "cg-oracle.tick2",
        Duration::from_secs(10),
    );
    // Now send rebound quit-char C-q (\x11): MUST quit the busy loop!
    send_both_raw(&mut gnu, &mut neo, b"\x11");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "rebound set-quit-char must match GNU 31.1"
    );
    assert!(
        gnu_res.contains(":elapsed-over-250ms t")
            && gnu_res.contains(":quit-char 17")
            && gnu_res.contains("(keyboard-quit 7)")
            && !gnu_res.contains("quoted-insert"),
        "unexpected GNU rebound quit-char baseline: {gnu_res}"
    );
}

#[test]
fn minibuffer_coalesced_cg_and_followup_key_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-coal-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-coal-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-coal-outcome 'unset)

(defun cg-coal-start ()
  (interactive)
  (with-current-buffer "*scratch*"
    (erase-buffer))
  (setq cg-coal-outcome 'unset)
  (setq cg-coal-outcome
        (condition-case err
            (minibuffer-with-setup-hook
                (lambda ()
                  (write-region "ready\n" nil cg-coal-ready nil 'silent))
              (list 'ok (read-from-minibuffer "CG-COAL: ")))
          (quit (list 'quit err :depth (minibuffer-depth)))))
  (run-with-timer
   0.4 nil
   (lambda ()
     (write-region
      (format "%S\n"
              (list :outcome cg-coal-outcome
                    :scratch (with-current-buffer "*scratch*"
                               (buffer-substring-no-properties (point-min) (point-max)))))
      nil cg-coal-result nil 'silent))))

(global-set-key (kbd "C-c c") #'cg-coal-start)
"#;

    let probe = write_shared_temp_file("cg-coal-y.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03c");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    let prompt_seen = |grid: &[String]| grid.iter().any(|row| row.contains("CG-COAL: "));
    gnu.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    neo.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    // Coalesced C-g + follow-up ordinary key in a single PTY write: C-g must
    // abort the minibuffer first, then `y` self-inserts into `*scratch*`.
    send_both_raw(&mut gnu, &mut neo, b"\x07y");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "coalesced C-g + follow-up key in minibuffer must match GNU 31.1"
    );
    assert!(
        gnu_res.contains("(minibuffer-quit)") && gnu_res.contains(":scratch \"y\""),
        "unexpected GNU coalesced C-g + y baseline: {gnu_res}"
    );
}

#[test]
fn minibuffer_coalesced_cg_and_eval_expression_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-ev-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-ev-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-ev-outcome 'unset)
(defvar cg-ev-after 'unset)

(defun cg-ev-start ()
  (interactive)
  (setq cg-ev-outcome 'unset
        cg-ev-after 'unset)
  (setq cg-ev-outcome
        (condition-case err
            (minibuffer-with-setup-hook
                (lambda ()
                  (write-region "ready\n" nil cg-ev-ready nil 'silent))
              (list 'ok (read-from-minibuffer "CG-EV: ")))
          (quit (list 'quit err :depth (minibuffer-depth)))))
  (run-with-timer
   0.6 nil
   (lambda ()
     (write-region
      (format "%S\n"
              (list :outcome cg-ev-outcome
                    :after cg-ev-after
                    :depth (minibuffer-depth)))
      nil cg-ev-result nil 'silent))))

(global-set-key (kbd "C-c e") #'cg-ev-start)
"#;

    let probe = write_shared_temp_file("cg-coal-eval.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03e");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    let prompt_seen = |grid: &[String]| grid.iter().any(|row| row.contains("CG-EV: "));
    gnu.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    neo.read_until(Duration::from_secs(6), prompt_seen)
        .require();
    // Coalesced C-g + M-: eval-expression in a single PTY write (the exact
    // helm_gitignore_test shape): C-g must abort the minibuffer first so M-:
    // evaluates at top level instead of typing into the prompt.
    send_both_raw(&mut gnu, &mut neo, b"\x07\x1b:(setq cg-ev-after 'ran)\r");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "coalesced C-g + M-: eval-expression must match GNU 31.1"
    );
    assert!(
        gnu_res.contains("(minibuffer-quit)")
            && gnu_res.contains(":after ran")
            && gnu_res.contains(":depth 0"),
        "unexpected GNU coalesced C-g + M-: baseline: {gnu_res}"
    );
}

#[test]
fn inhibit_quit_busy_keys_before_cg_preserve_gnu_order() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-ord-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-ord-mid (expand-file-name "cg-oracle.mid" (getenv "HOME")))
(defvar cg-ord-result (expand-file-name "cg-oracle.result" (getenv "HOME")))

(defun cg-ord-start ()
  (interactive)
  (run-with-timer
   0.1 nil
   (lambda ()
     (let ((inhibit-quit t)
           (wt0 (float-time))
           (mid-sent nil))
       (write-region "ready\n" nil cg-ord-ready nil 'silent)
       (while (< (- (float-time) wt0) 0.5)
         (when (and (not mid-sent) (> (- (float-time) wt0) 0.2))
           (setq mid-sent t)
           (write-region "mid\n" nil cg-ord-mid nil 'silent)))
       (let* ((e1 (read-event nil nil 3))
              (e2 (read-event nil nil 3))
              (e3 (read-event nil nil 3)))
         (write-region
          (format "%S\n" (list :events (list e1 e2 e3) :qf quit-flag))
          nil cg-ord-result nil 'silent))))))

(global-set-key (kbd "C-c o") #'cg-ord-start)
"#;

    let probe = write_shared_temp_file("cg-ord.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03o");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    // Queue ordinary keys `ab` while busy under inhibit-quit t.
    send_both_raw(&mut gnu, &mut neo, b"ab");
    wait_for_file(&mut gnu, &mut neo, "cg-oracle.mid", Duration::from_secs(10));
    // Now send C-g while still busy: when read-event runs next, pre-queued
    // `a` and `b` must be returned before synthesized `7` (GNU keyboard.c:4092-4100).
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "pre-queued keys before C-g under inhibit-quit must match GNU 31.1"
    );
    assert!(
        gnu_res.contains(":events (97 98 7)") && gnu_res.contains(":qf nil"),
        "unexpected GNU keys-before-C-g baseline: {gnu_res}"
    );
}

#[test]
fn jit_compiled_tight_loop_on_main_cg_interrupts_and_matches_gnu() {
    const PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defvar cg-jit-ready (expand-file-name "cg-oracle.ready" (getenv "HOME")))
(defvar cg-jit-caught (expand-file-name "cg-oracle.caught" (getenv "HOME")))
(defvar cg-jit-result (expand-file-name "cg-oracle.result" (getenv "HOME")))
(defvar cg-jit-cmds nil)
(defvar cg-jit-busy 'unset)

;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (% i 256))) (setq i (1+ i))) acc))
(fset 'cg-tight-loop
      (make-byte-code
       257
       (apply #'unibyte-string
              '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135))
       [0 256]
       6))

(defun cg-jit-start ()
  (interactive)
  (setq cg-jit-cmds nil
        cg-jit-busy 'unset)
  (with-current-buffer "*scratch*"
    (erase-buffer))
  (with-current-buffer "*Messages*"
    (let ((inhibit-read-only t))
      (erase-buffer)))
  (add-hook 'post-command-hook
            (lambda ()
              (push (list this-command last-command-event) cg-jit-cmds)))
  (run-with-timer
   0.15 nil
   (lambda ()
     (let ((inhibit-quit nil))
       ;; Warm `cg-tight-loop` past Neomacs's JIT HOT_THRESHOLD (1000) so Main
       ;; enters native JIT code before `C-g` arrives (GNU runs the identical
       ;; byte-code object; this session never calls `neomacs-make-parallel-thread`,
       ;; so legacy JIT stays intact, while `nmjit` Main-quit parity is covered
       ;; by `slice_3_1_tests::nmjit_main_compiled_loop_*`).
       (let ((k 0))
         (while (< k 1200)
           (cg-tight-loop 10)
           (setq k (1+ k))))
       (clear-this-command-keys t)
       (write-region "ready\n" nil cg-jit-ready nil 'silent)
       (setq cg-jit-busy
             (condition-case err
                 (list 'finished (cg-tight-loop 20000000000))
               (quit
                (list 'quit err
                      :rk-has-cg (and (seq-position (recent-keys) 7) t)
                      :qf quit-flag))))
       (write-region "caught\n" nil cg-jit-caught nil 'silent))))
  (run-with-timer
   1.4 nil
   (lambda ()
     (let ((quit-msg
            (with-current-buffer "*Messages*"
              (save-excursion
                (goto-char (point-min))
                (and (search-forward "Quit" nil t) t))))
           (inserted (with-current-buffer "*scratch*"
                       (buffer-substring-no-properties (point-min) (point-max)))))
       (write-region
        (format "%S\n"
                (list :busy cg-jit-busy
                      :cmds (nreverse cg-jit-cmds)
                      :quit-msg quit-msg
                      :inserted inserted))
        nil cg-jit-result nil 'silent)))))

(global-set-key (kbd "C-c j") #'cg-jit-start)
"#;

    let probe = write_shared_temp_file("cg-jit-loop.el", PROBE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", probe.path().display()));

    send_both_raw(&mut gnu, &mut neo, b"\x03j");
    wait_for_file(&mut gnu, &mut neo, READY_FILE, Duration::from_secs(10));
    // Single physical C-g while Main is running the tight byte-code / JIT loop.
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    wait_for_file(&mut gnu, &mut neo, CAUGHT_FILE, Duration::from_secs(10));
    // Follow-up ordinary key to prove Main stays responsive after the quit.
    send_both_raw(&mut gnu, &mut neo, b"y");
    wait_for_file(&mut gnu, &mut neo, RESULT_FILE, Duration::from_secs(10));

    let (gnu_res, neo_res) = read_pair_result(&gnu, &neo);
    assert_eq!(
        neo_res, gnu_res,
        "C-g interrupting a JIT-compiled tight loop on Main must match GNU 31.1"
    );
    assert!(
        gnu_res.contains(":busy (quit (quit) :rk-has-cg nil :qf nil)")
            && gnu_res.contains(":quit-msg nil")
            && gnu_res.contains(":inserted \"y\""),
        "unexpected GNU tight-loop C-g baseline: {gnu_res}"
    );
}
