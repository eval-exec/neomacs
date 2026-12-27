//! Windows opened by a daemon on macOS.
//!
//! A macOS daemon can always reach the window server, so GNU's `emacsclient -c`
//! falls back to a display called "ns" (`lib-src/emacsclient.c:625`) and the
//! daemon opens it with its first frame (`lisp/term/ns-win.el:807`).

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

/// Start a foreground daemon and a real client next to the editor under test,
/// open and close windows, and report what the daemon says about its frames.
#[test]
fn oracle_macos_daemon_opens_closes_and_reopens_client_windows() {
    assert_oracle_parity_expect(
        r#"(let* ((dir (file-name-as-directory (make-temp-file "nvw" t)))
                  (socket (concat dir "s"))
                  ;; The harness's TERM=dumb makes the server refuse clients.
                  (process-environment
                   (append '("DISPLAY" "WAYLAND_DISPLAY" "TERM=xterm")
                           process-environment))
                  (client (seq-find #'file-executable-p
                                    (mapcar (lambda (name)
                                              (expand-file-name
                                               name invocation-directory))
                                            '("neomacsclient" "emacsclient"))))
                  (daemon nil)
                  (call
                   (lambda (&rest args)
                     (with-temp-buffer
                       (let* ((process
                               (apply #'start-process "client" (current-buffer)
                                      client "-s" socket args)))
                         (set-process-sentinel process #'ignore)
                         (with-timeout (40 (delete-process process) 'timeout)
                           (while (process-live-p process)
                             (accept-process-output process 0.05))
                           (cons (process-exit-status process)
                                 (ignore-errors
                                   (car (read-from-string
                                         (buffer-string))))))))))
                  (frames
                   (lambda ()
                     (cdr (funcall
                           call "-e"
                           (prin1-to-string
                            '(mapcar
                              (lambda (frame)
                                (list (and (window-system frame) t)
                                      (equal (frame-parameter frame 'display)
                                             (and (window-system frame)
                                                  (system-name)))
                                      (equal (terminal-name frame)
                                             (system-name))
                                      (buffer-name
                                       (window-buffer
                                        (frame-selected-window frame)))))
                              (frame-list)))))))
                  (close
                   (lambda ()
                     (funcall
                      call "-e"
                      (prin1-to-string
                       '(progn
                          (dolist (frame (frame-list))
                            (when (window-system frame) (delete-frame frame)))
                          (list (length (frame-list)) (frame-initial-p))))))))
             (set-file-modes dir #o700)
             (write-region "text" nil (concat dir "file.txt") nil 'silent)
             (unwind-protect
                 (progn
                   (setq daemon
                         (make-process
                          :name "daemon" :connection-type 'pipe
                          :sentinel #'ignore
                          :command (list (expand-file-name invocation-name
                                                           invocation-directory)
                                         "-Q" (concat "--fg-daemon=" socket))))
                   (with-timeout (40 (error "The daemon did not start"))
                     (while (not (file-exists-p socket))
                       (accept-process-output nil 0.05)))
                   (list
                    (funcall frames)
                    (car (funcall call "-c" "-n" (concat dir "file.txt")))
                    (funcall frames)
                    (car (funcall call "-c" "-n" "-d" "other"))
                    (length (funcall frames))
                    (funcall close)
                    (car (funcall call "-c" "-n" (concat dir "file.txt")))
                    (funcall frames)
                    (progn
                      (funcall call "-e" "(kill-emacs 7)")
                      (with-timeout (20 'still-running)
                        (while (process-live-p daemon)
                          (accept-process-output daemon 0.05))
                        (process-exit-status daemon)))))
               (when (process-live-p daemon)
                 (delete-process daemon))
               (delete-directory dir t)))"#,
        expect![[
            r#""OK (((nil t nil \"*scratch*\")) 0 ((t t t \"file.txt\") (nil t nil \"*scratch*\")) 0 3 (0 1 t) 0 ((t t t \"file.txt\") (nil t nil \"*scratch*\")) 7)""#
        ]],
    );
}
