//! `--daemon` startup on macOS.
//!
//! Apple's frameworks abort in a process that forked without exec, so GNU's NS
//! build re-executes itself (`src/emacs.c:197-217, 1878-1918`).

use super::common::{assert_oracle_deviation_with_env_expect, assert_oracle_parity_expect};
use expect_test::expect;

/// Start a background daemon of the editor under test, wait for its launcher,
/// and return the launcher's status with what the daemon says about itself.
/// The daemon waits for the `go` file, so it exits only after its launcher.
fn daemon_report(options: &str) -> String {
    format!(
        r#"(let* ((dir (file-name-as-directory (make-temp-file "nvd" t)))
                  (name (file-name-nondirectory (directory-file-name dir)))
                  (report (concat dir "report"))
                  (pid-file (concat dir "pid"))
                  (default-directory dir)
                  (probe
                   `(progn
                      (let ((attrs (process-attributes (emacs-pid))))
                        (with-temp-file ,(concat dir "pid.partial")
                          (prin1 (list (emacs-pid)
                                       (alist-get 'start attrs)
                                       (alist-get 'comm attrs))
                                 (current-buffer)))
                        (rename-file ,(concat dir "pid.partial") ,pid-file t))
                      (run-with-timer
                       0.05 0.05
                       (lambda ()
                         (cond
                          ((not (file-directory-p ,dir))
                           (kill-emacs))
                          ((file-exists-p ,(concat dir "go"))
                           (with-temp-file ,(concat dir "partial")
                             (prin1
                              (list (equal (daemonp) ,name)
                                    noninteractive
                                    (file-relative-name default-directory
                                                        ,(file-truename dir))
                                    (= (emacs-pid)
                                       (alist-get 'pgrp (process-attributes
                                                         (emacs-pid))))
                                    (cdr command-line-args)
                                    (seq-filter
                                     (lambda (entry)
                                       (string-match-p "\\`[A-Z_]*DAEMON" entry))
                                     process-environment))
                              (current-buffer)))
                           (rename-file ,(concat dir "partial") ,report)
                           (kill-emacs)))))))
                  status)
             (make-directory (concat dir "sub"))
             (unwind-protect
                 (progn
                   (setq status
                         (apply #'call-process
                                (expand-file-name invocation-name
                                                  invocation-directory)
                                nil nil nil
                                (append
                                 {options}
                                 (list (concat "--daemon=" name)
                                       "--eval" (prin1-to-string probe)
                                       "--eval" "(ignore)"))))
                   (write-region "" nil (concat dir "go") nil 'silent)
                   (when (eql status 0)
                     (with-timeout (30 (setq status 'no-report))
                       (while (not (file-exists-p report))
                         (sleep-for 0.05))))
                   (list status
                         (and (file-exists-p report)
                              (let ((value (with-temp-buffer
                                             (insert-file-contents report)
                                             (read (current-buffer)))))
                                (setf (nth 4 value)
                                      (delete (prin1-to-string probe)
                                              (nth 4 value)))
                                value))))
               (unless (file-exists-p report)
                 (when (file-exists-p pid-file)
                   (let* ((identity (ignore-errors
                                      (with-temp-buffer
                                        (insert-file-contents pid-file)
                                        (read (current-buffer)))))
                          (daemon-pid (and (consp identity) (nth 0 identity)))
                          (daemon-start (and (consp identity) (nth 1 identity)))
                          (daemon-comm (and (consp identity) (nth 2 identity)))
                          (same-daemon-p
                           (lambda ()
                             (let ((attrs (and (integerp daemon-pid)
                                               daemon-start
                                               (process-attributes daemon-pid))))
                               (and attrs
                                    (equal (alist-get 'start attrs) daemon-start)
                                    (equal (alist-get 'comm attrs) daemon-comm))))))
                     (when (funcall same-daemon-p)
                       (ignore-errors (signal-process daemon-pid 'SIGTERM))
                       (with-timeout (5 nil)
                         (while (funcall same-daemon-p)
                           (sleep-for 0.05)))
                       (when (funcall same-daemon-p)
                         (ignore-errors (signal-process daemon-pid 'SIGKILL)))))))
               (delete-directory dir t)))"#
    )
}

/// The form passes `--chdir` because GNU otherwise starts in the home
/// directory when standard input is not a terminal (`src/emacs.c:2050-2078`),
/// a separate rule that Neomacs does not have.
#[test]
fn oracle_macos_background_daemon_starts_and_detaches() {
    assert_oracle_parity_expect(
        &daemon_report("(list \"-Q\" \"--chdir\" (concat dir \"sub\"))"),
        expect![[r#""OK (0 (t nil \"sub/\" t (\"--eval\" \"--eval\" \"(ignore)\") nil))""#]],
    );
}

/// GNU's re-executed process applies `--chdir` a second time, from inside the
/// new directory, so a relative one fails.  Neomacs re-executes from the
/// original directory.
#[test]
fn oracle_macos_background_daemon_honors_a_relative_chdir() {
    assert_oracle_deviation_with_env_expect(
        &daemon_report("(list \"-Q\" \"--chdir\" \"sub\")"),
        &[],
        expect![[r#""OK (1 nil)""#]],
        r#""OK (0 (t nil \"sub/\" t (\"--eval\" \"--eval\" \"(ignore)\") nil))""#,
    );
}
