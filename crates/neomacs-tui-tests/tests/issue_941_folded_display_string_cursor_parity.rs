#![cfg(unix)]
//! Issue #941 TUI oracle: interactive `C-n`/`C-p`/`C-b`/`C-e` motion across a
//! folded outline heading with a trailing blank-line `'display` string (the
//! indent-bars row shape via `char-property-alias-alist`), or across any
//! display/overlay-string newline, must match attested GNU Emacs 31.1
//! cell-for-cell (both screen grid and TTY hardware cursor position).

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, resize_both, send_both_raw,
    settle_session, wait_for_both,
};

fn settle_both(gnu: &mut neomacs_tui_tests::TuiSession, neo: &mut neomacs_tui_tests::TuiSession) {
    std::thread::scope(|scope| {
        scope.spawn(|| settle_session(gnu));
        settle_session(neo);
    });
}

#[test]
fn issue_941_folded_display_string_cursor_matches_gnu_tty() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 26, 100);
    settle_both(&mut gnu, &mut neo);

    // 1. #941 folded outline + blank-line `'indent-bars-display` alias.
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*t-941-fold*"))
             (erase-buffer)
             (insert ";; * Top\n\n;; ** vterm\n(use-package vterm\n    :ensure t\n    :config\n    (setq vterm-keymap-exceptions\n\t    (remove \"M-n\" vterm-keymap-exceptions))\n    :bind\n    (:map vterm-mode-map\n        (\"C-p\" . vterm-send-up)\n        (\"C-n\" . vterm-send-down)))\n\n;; ** new\n(+ 1 2)\n")
             (emacs-lisp-mode)
             (setq-local outline-regexp ";; \\*+ ")
             (outline-minor-mode 1)
             (setq-local char-property-alias-alist (copy-tree char-property-alias-alist))
             (push 'indent-bars-display (alist-get 'display char-property-alias-alist))
             (let ((inhibit-modification-hooks t))
               (save-excursion
                 (goto-char (point-min))
                 (search-forward ";; ** new")
                 (beginning-of-line)
                 (put-text-property (1- (point)) (point) 'indent-bars-display "  | | |\n")))
             (outline-hide-body)
             (delete-other-windows)
             (goto-char (point-min))
             (search-forward ";; ** vterm")
             (beginning-of-line)
             (recenter)
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(6), |grid| {
        grid.iter().any(|row| row.contains("*t-941-fold*"))
            && grid.iter().any(|row| row.contains(";; ** vterm..."))
    })
    .require();
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-fold-setup", &gnu, &neo);

    // Interactive C-n / C-p across the folded heading (exercises CursorOnlyReplay).
    for (label, key) in [
        ("941-fold-Cn-1", &b"\x0e"[..]),
        ("941-fold-Cp-1", &b"\x10"[..]),
        ("941-fold-Cn-2", &b"\x0e"[..]),
    ] {
        send_both_raw(&mut gnu, &mut neo, key);
        settle_both(&mut gnu, &mut neo);
        assert_pair_exact_display(label, &gnu, &neo);
    }

    // Open ";; ** new", move into its body, then C-p back up to ";; ** new".
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn (outline-show-entry) (forward-line 1) (recenter) (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(6), |grid| {
        grid.iter().any(|row| row.contains("(+ 1 2)"))
    })
    .require();
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-fold-body", &gnu, &neo);

    send_both_raw(&mut gnu, &mut neo, b"\x10"); // C-p
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-fold-bCp", &gnu, &neo);

    // 2. Plain `'display` string ending in newline (no fold): C-n across it.
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*t-941-nl*"))
             (erase-buffer)
             (insert "hello\nworld\n")
             (put-text-property 6 7 'display "  | | |\n")
             (goto-char 1)
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(6), |grid| {
        grid.iter().any(|row| row.contains("*t-941-nl*"))
            && grid.iter().any(|row| row.contains("hello  | | |"))
    })
    .require();
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-plain-disp-nl-setup", &gnu, &neo);

    send_both_raw(&mut gnu, &mut neo, b"\x0e"); // C-n
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-plain-disp-nl-Cn", &gnu, &neo);

    // 3. Overlay before-string "PRE\n": C-b back to pos 1.
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*t-941-ovb*"))
             (erase-buffer)
             (insert "world\n")
             (let ((ov (make-overlay 1 1)))
               (overlay-put ov 'before-string "PRE\n"))
             (goto-char 2)
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(6), |grid| {
        grid.iter().any(|row| row.contains("*t-941-ovb*"))
            && grid.iter().any(|row| row.contains("PRE"))
    })
    .require();
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-ov-before-setup", &gnu, &neo);

    send_both_raw(&mut gnu, &mut neo, b"\x02"); // C-b
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-ov-before-Cb", &gnu, &neo);

    // 4. Overlay after-string "POST\n" at newline: C-e to EOL.
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*t-941-ova*"))
             (erase-buffer)
             (insert "hello\nworld\n")
             (let ((ov (make-overlay 6 6)))
               (overlay-put ov 'after-string "POST\n"))
             (goto-char 1)
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(6), |grid| {
        grid.iter().any(|row| row.contains("*t-941-ova*"))
            && grid.iter().any(|row| row.contains("helloPOST"))
    })
    .require();
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-ov-after-setup", &gnu, &neo);

    send_both_raw(&mut gnu, &mut neo, b"\x05"); // C-e
    settle_both(&mut gnu, &mut neo);
    assert_pair_exact_display("941-ov-after-Ce", &gnu, &neo);
}
