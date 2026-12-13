//! Terminal callers retain the full Emacs character validation contract.
#![cfg(unix)]
use neomacs_tui_tests::{TuiLaunch, TuiSession, TuiTempDirectory, TuiTerminalConfig};
use std::time::Duration;

#[test]
fn font_get_glyphs_rejects_the_absent_terminal_font() {
    use crate::support::{assert_pair_exact_display, boot_pair, eval_expression, wait_for_both};

    let (mut gnu, mut neo) = boot_pair("");
    let expression = r#"(progn
      (erase-buffer) (insert "x") (goto-char (point-min))
      (let ((font (font-at (point-min))))
        (format "FONT-GLYPHS:%S"
          (list noninteractive (display-graphic-p) font
            (condition-case err (font-get-glyphs font 0 1 "x")
              (error err))))))"#;
    eval_expression(&mut gnu, &mut neo, expression);
    let expected = "\"FONT-GLYPHS:(nil nil nil (wrong-type-argument font-object nil))\"";
    let completed = |grid: &[String]| grid.iter().any(|row| row.trim() == expected);
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), completed).require();
    for session in [&gnu, &neo] {
        assert!(
            completed(&session.text_grid()),
            "{} did not publish the terminal font result:\n{}",
            session.name,
            session.text_grid().join("\n"),
        );
    }
    assert_pair_exact_display("font_get_glyphs_absent_terminal_font", &gnu, &neo);
}

#[test]
fn font_coverage_validates_non_unicode_characters_before_frame_in_terminal() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    for binary in [gnu, neomacs_tui_tests::neomacs_binary()] {
        let home = TuiTempDirectory::new("font-coverage-");
        let launch = TuiLaunch::new(binary.as_os_str())
            .arg("-nw")
            .arg("-Q")
            .arg("--eval")
            .arg(
                r#"(progn
              (switch-to-buffer (get-buffer-create "font-coverage"))
              (erase-buffer)
              (insert (format "FONT-COVERAGE: %S"
                (mapcar (lambda (ch)
                          (condition-case err (font-has-char-p (font-spec) ch 1)
                            (wrong-type-argument (cdr err))))
                        '(#xd800 #x110000 #x3fffff))))
              (set-buffer-modified-p nil))"#,
            )
            .env("HOME", home.path());
        let mut session = TuiSession::spawn_launch_on_terminal(
            launch,
            "font coverage",
            TuiTerminalConfig::new("xterm-256color", 30, 100),
        );
        let expected = "FONT-COVERAGE: ((framep 1) (framep 1) (framep 1))";
        session
            .read_until(Duration::from_secs(20), |grid| {
                grid.iter().any(|row| row.contains(expected))
            })
            .require();
        assert!(
            session.text_grid().iter().any(|row| row.contains(expected)),
            "{}: {:?}",
            binary.display(),
            session.text_grid()
        );
        session.send_keys("C-x C-c");
    }
}
