#![cfg(unix)]
//! Ordinary terminal text and menu-bar cell attributes match GNU Emacs 31.1
//! `realize_tty_face` (`src/xfaces.c:6702-6822`) and `turn_on_face`
//! (`src/term.c:2046-2128`):
//!
//! - Weight: `FONT_WEIGHT_NAME_NUMERIC > 100` (`semi-bold` and heavier are
//!   bold; `medium` and lighter are not).
//! - Slant: `FONT_SLANT_NAME_NUMERIC != 100` (`italic`, `oblique`,
//!   `reverse-italic`, and `reverse-oblique` are all italic on TTY; `normal`
//!   is not).
//! - Inverse video and crossed `unspecified-bg`/`unspecified-fg` default
//!   colors emit standout/inverse identically to GNU.
//! - The TTY menu bar carries the full realized `CellAttrs` (including slant,
//!   underline, and semi-bold), not a lossy subset.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, TuiTerminalConfig};
use std::time::Duration;

const FIXTURE: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t)
(setq initial-scratch-message nil)
(menu-bar-mode 1)
(set-face-attribute 'menu nil
                    :weight 'semi-bold
                    :slant 'reverse-italic
                    :underline t
                    :foreground "yellow"
                    :background "blue")

(defun tty-face-attrs-setup ()
  (switch-to-buffer (get-buffer-create "*tty-attrs*"))
  (erase-buffer)
  (let ((samples
         '(("W-NORMAL"  (:weight normal))
           ("W-MEDIUM"  (:weight medium))
           ("W-SEMI"    (:weight semi-bold))
           ("W-BOLD"    (:weight bold))
           ("W-BLACK"   (:weight black))
           ("S-NORMAL"  (:slant normal))
           ("S-ITALIC"  (:slant italic))
           ("S-OBLIQUE" (:slant oblique))
           ("S-RITALIC" (:slant reverse-italic))
           ("S-ROBLIQ"  (:slant reverse-oblique))
           ("INV-DEF"   (:inverse-video t))
           ("INV-FG"    (:foreground "red" :inverse-video t))
           ("INV-BOTH"  (:foreground "red" :background "blue" :inverse-video t))
           ("CROSS-DEF" (:foreground "unspecified-bg" :background "unspecified-fg"))
           ("COMBO"     (:weight semi-bold :slant reverse-oblique :underline t :foreground "green")))))
    (dolist (entry samples)
      (insert (propertize (car entry) 'face (cadr entry)) "\n")))
  (insert "TTY-ATTRS-READY\n")
  (goto-char (point-min)))

(tty-face-attrs-setup)
"#;

fn cell_signature(
    cell: Option<&vt100::Cell>,
) -> Option<(String, vt100::Color, vt100::Color, [bool; 4])> {
    cell.map(|c| {
        (
            c.contents().trim_end().to_owned(),
            c.fgcolor(),
            c.bgcolor(),
            [c.bold(), c.italic(), c.underline(), c.inverse()],
        )
    })
}

fn assert_rows_match_gnu(
    gnu: &TuiSession,
    neo: &TuiSession,
    rows: std::ops::Range<u16>,
    cols: std::ops::Range<u16>,
    label: &str,
) {
    let (gnu, neo) = (gnu.screen(), neo.screen());
    let mut differences = Vec::new();
    for row in rows {
        for col in cols.clone() {
            let g = cell_signature(gnu.cell(row, col));
            let n = cell_signature(neo.cell(row, col));
            if g != n {
                differences.push(format!("({row}, {col}): GNU {g:?}, Neomacs {n:?}"));
            }
        }
    }
    assert!(
        differences.is_empty(),
        "{label}: {} cells differ, first {:#?}\nGNU:\n{}\nNeomacs:\n{}",
        differences.len(),
        &differences[..differences.len().min(8)],
        gnu.contents(),
        neo.contents(),
    );
}

#[test]
fn ordinary_tty_text_and_menu_bar_attrs_match_gnu() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("tty-face-attrs.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write fixture");
    let arguments = format!("-l {}", fixture.display());
    let terminal = TuiTerminalConfig::new("xterm-256color", 24, 80);
    let mut gnu = TuiSession::gnu_emacs_on_terminal(&arguments, terminal.clone());
    let mut neo = TuiSession::neomacs_on_terminal(&arguments, terminal);
    let ready = |grid: &[String]| grid.iter().any(|row| row.contains("TTY-ATTRS-READY"));
    gnu.read_until(Duration::from_secs(20), ready);
    neo.read_until(Duration::from_secs(20), ready);
    read_both(&mut gnu, &mut neo, Duration::from_millis(500));
    assert!(
        ready(&gnu.text_grid()),
        "GNU did not reach TTY-ATTRS-READY:\n{}",
        gnu.screen().contents()
    );
    assert!(
        ready(&neo.text_grid()),
        "Neomacs did not reach TTY-ATTRS-READY:\n{}",
        neo.screen().contents()
    );

    // Verify full-screen cell, color, menu-bar, mode-line, and cursor parity
    // against GNU Emacs 31.1 (also satisfies the `TextAndCells` guard ratchet).
    assert_pair_exact_display("ordinary TTY text and menu bar attrs", &gnu, &neo);

    // Also assert exact per-cell SGR attribute bits (`bold`, `italic`,
    // `underline`, `inverse`) on the menu bar and all 15 sample text rows so
    // an attribute drop cannot hide behind style-group equivalence.
    assert_rows_match_gnu(&gnu, &neo, 0..1, 0..4, "menu bar File heading");
    assert_rows_match_gnu(&gnu, &neo, 1..16, 0..20, "ordinary TTY text rows");
}
