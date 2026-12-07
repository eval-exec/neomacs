use super::{StringCapability, TerminalCapabilityDatabase};
use super::{
    terminal_size_from_env_values, tty_attribute_capabilities, tty_enter_sequence,
    tty_erase_char_value, tty_leave_sequence,
};
use neomacs_display_runtime::tty_input::{TerminalCellSize, TerminalColumns, TerminalRows};
use neovm_core::emacs_core::value::Value;

/// A terminal database standing in for one terminfo entry's colour block --
/// GNU's `op`, `AF`, `AB` and `Co`, which `init_tty` reads together
/// (src/term.c:4602-4616).
///
/// `op` is a parameter and not a fixture detail: it is the gate, and a database
/// that always had it could not measure the rule.
struct ColorBlockDatabase {
    orig_pair: bool,
    colors: Option<i32>,
}

impl TerminalCapabilityDatabase for ColorBlockDatabase {
    fn get_string(&mut self, cap: StringCapability<'_>) -> Option<Vec<u8>> {
        match cap {
            StringCapability::Termcap("op") if self.orig_pair => Some(b"\x1b[39;49m".to_vec()),
            StringCapability::Termcap("AF") => Some(b"\x1b[3%p1%dm".to_vec()),
            StringCapability::Termcap("AB") => Some(b"\x1b[4%p1%dm".to_vec()),
            _ => None,
        }
    }

    fn get_termcap_number(&mut self, cap: &str) -> Option<i32> {
        (cap == "Co").then_some(self.colors).flatten()
    }

    fn get_flag(&mut self, _cap: super::super::terminal_capabilities::FlagCapability<'_>) -> bool {
        false
    }
}

fn database(
    colors: Option<i32>,
) -> impl FnOnce(&str) -> Option<Box<dyn TerminalCapabilityDatabase>> {
    move |_term| {
        Some(Box::new(ColorBlockDatabase {
            orig_pair: true,
            colors,
        }) as Box<dyn TerminalCapabilityDatabase>)
    }
}

fn database_without_op(
    colors: Option<i32>,
) -> impl FnOnce(&str) -> Option<Box<dyn TerminalCapabilityDatabase>> {
    move |_term| {
        Some(Box::new(ColorBlockDatabase {
            orig_pair: false,
            colors,
        }) as Box<dyn TerminalCapabilityDatabase>)
    }
}

fn no_database(_term: &str) -> Option<Box<dyn TerminalCapabilityDatabase>> {
    None
}

fn cells(
    colorterm: &str,
    term: &str,
    open: impl FnOnce(&str) -> Option<Box<dyn TerminalCapabilityDatabase>>,
) -> i64 {
    tty_attribute_capabilities(colorterm, term, open).color_cells()
}

/// GNU reads the colour count out of the terminal database -- `init_tty` does
/// `tty->TN_max_colors = tgetnum ("Co")` (src/term.c:4616) -- never out of the
/// TERM name, and that number decides how many entries `tty-color-alist` gets
/// and which `((class color) (min-colors N) ...)` specs match.
///
/// Measured in a PTY with COLORTERM unset, both editors:
///   TERM=rxvt-16color   GNU => cells 16, alist 16;  Neomacs before => 8, 8
///   TERM=linux-16color  GNU => cells 16, alist 8;   Neomacs before => 8, 8
#[test]
fn color_cells_come_from_the_terminal_database_not_the_name() {
    assert_eq!(cells("", "rxvt-16color", database(Some(16))), 16);
    assert_eq!(cells("", "linux-16color", database(Some(16))), 16);
    assert_eq!(cells("", "screen-256color", database(Some(256))), 256);
    assert_eq!(cells("", "xterm", database(Some(8))), 8);
    // A name that says 256 does not make it so: the entry is the authority.
    assert_eq!(cells("", "wrapper-256color", database(Some(8))), 8);
}

/// GNU treats `tgetnum ("Co")` == -1 as "no colours", and a monochrome entry is
/// not a reason to guess from the name either.
#[test]
fn a_terminal_that_reports_no_colors_has_none() {
    assert_eq!(cells("", "vt100", database(None)), 0);
    assert_eq!(cells("", "vt100", database(Some(-1))), 0);
    assert_eq!(cells("", "vt100", database(Some(0))), 0);
}

/// `COLORTERM` does NOT stay ahead of the database, and that is ledger 193's
/// correction to this pin.
///
/// GNU reads it in the LAST arm of a chain that lives inside the `op` gate,
/// and compares it with `strcasecmp (bg, "truecolor")` -- so it cannot promote
/// a terminal that has no `op`, and it is not read at all for any other
/// spelling.  Measured in a pty against GNU 31.0.90:
///
/// ```text
///   TERM=xterm      COLORTERM=24bit      GNU 8   this port, before 16777216
///   TERM=amiga-vnc  COLORTERM=truecolor  GNU 0   this port, before 16777216
/// ```
///
/// The previous spelling of this test asserted the 16777216 for `24bit`, which
/// was the divergence rather than the rule -- ledger 180's "a pin can be
/// asserting the divergence".
#[test]
fn colorterm_is_gnus_last_arm_and_not_a_shortcut_past_the_database() {
    assert_eq!(
        cells("truecolor", "screen-256color", database(Some(256))),
        16_777_216
    );
    assert_eq!(cells("TrueColor", "xterm", database(Some(8))), 16_777_216);
    // GNU's test is an exact strcasecmp, so these are not truecolor.
    assert_eq!(cells("24bit", "xterm", database(Some(8))), 8);
    assert_eq!(cells("rxvt", "xterm", database(Some(8))), 8);
    // And no COLORTERM opens GNU's `op` gate.
    assert_eq!(cells("truecolor", "xterm", database_without_op(Some(8))), 0);

    // An unset TERM: GNU exits with "Please set the environment variable TERM"
    // (src/term.c:4874-4877); this port keeps running and claims no colour.
    assert_eq!(cells("", "", database(Some(8))), 0);
    assert_eq!(cells("truecolor", "", database(Some(8))), 0);
}

/// `dumb` needs no special case: GNU refuses to run on it at all
/// ("Terminal type \"dumb\" is not powerful enough to run Emacs", measured in a
/// pty), and its terminfo entry has no `op`, so the `op` gate answers zero for
/// it the same way it answers zero for `amiga-vnc`.
#[test]
fn a_terminal_with_no_op_is_monochrome_whatever_co_says() {
    assert_eq!(cells("", "dumb", database_without_op(Some(8))), 0);
    assert_eq!(cells("", "amiga-vnc", database_without_op(Some(16))), 0);
    assert!(
        !tty_attribute_capabilities("", "amiga-vnc", database_without_op(Some(16)))
            .supports_color()
    );
}

/// The name heuristic survives only where GNU would have refused to start at
/// all ("Terminal type X is not defined"), so it is a fallback, not the rule --
/// and it is now the count carried by `TtyColorSource::NoDatabase`, which is
/// the same state the writer's fixed ANSI rule belongs to, rather than a
/// second answer beside a resolved one.
#[test]
fn an_unreadable_entry_falls_back_to_the_name() {
    assert_eq!(cells("", "screen-256color", no_database), 256);
    assert_eq!(cells("", "rxvt-16color", no_database), 8);
    assert!(
        tty_attribute_capabilities("", "rxvt-16color", no_database)
            .colors
            .allows_ansi_fallback(),
        "the guessed count belongs to the state that has no `setaf` to spell with"
    );
}

#[test]
fn terminal_size_from_env_values_uses_positive_columns_and_lines() {
    assert_eq!(
        terminal_size_from_env_values(Some("160".to_string()), Some("50".to_string())),
        Some(TerminalCellSize::new(
            TerminalColumns::from(160_u32),
            TerminalRows::from(50_u32),
        ))
    );
}

#[test]
fn terminal_size_from_env_values_rejects_missing_zero_or_invalid_values() {
    assert_eq!(
        terminal_size_from_env_values(None, Some("50".to_string())),
        None
    );
    assert_eq!(
        terminal_size_from_env_values(Some("160".to_string()), Some("0".to_string())),
        None
    );
    assert_eq!(
        terminal_size_from_env_values(Some("wide".to_string()), Some("50".to_string())),
        None
    );
}

#[test]
fn tty_lifecycle_enables_and_restores_gnu_input_modes() {
    assert_eq!(
        tty_enter_sequence(),
        b"\x1b[?1049h\x1b=\x1b[?1h\x1b[?2004h\x1b[?25l\x1b[2J"
    );
    assert_eq!(
        tty_leave_sequence(),
        b"\x1b[0m\x1b[?25h\x1b[?2004l\x1b[?1l\x1b>\x1b[?1049l"
    );
}

#[test]
fn tty_erase_char_value_mirrors_init_sys_modes() {
    // GNU src/sysdep.c init_sys_modes starts Vtty_erase_char at Qnil (1112)
    // and assigns c_cc[VERASE] only once it has a live tty (1130). Off a
    // terminal the value stays nil rather than becoming a number, which is
    // what `normal-erase-is-backspace-setup-frame' compares against ?\^H.
    assert_eq!(tty_erase_char_value(None), Value::NIL);
    // The two erase characters a terminal actually reports: DEL and C-h. On a
    // ^H terminal GNU enables normal-erase-is-backspace-mode and translates
    // C-h to DEL, so Backspace deletes instead of opening help.
    assert_eq!(tty_erase_char_value(Some(0x7f)), Value::fixnum(127));
    assert_eq!(tty_erase_char_value(Some(0x08)), Value::fixnum(8));
}

#[test]
fn terminal_size_query_success_keeps_zero_size_and_skips_environment() {
    use std::cell::Cell;

    let calls = Cell::new(0);
    let zero = TerminalCellSize::new(TerminalColumns::from(0_u32), TerminalRows::from(0_u32));
    let result = super::terminal_size_or_fallback(Ok(zero), || {
        calls.set(calls.get() + 1);
        Some(TerminalCellSize::new(
            TerminalColumns::from(160_u32),
            TerminalRows::from(50_u32),
        ))
    });
    assert_eq!(result, Some(zero));
    assert_eq!(calls.get(), 0);
}

#[test]
fn terminal_size_query_failure_preserves_full_u32_environment_dimensions() {
    use std::cell::Cell;

    let calls = Cell::new(0);
    let expected = TerminalCellSize::new(
        TerminalColumns::from(u32::MAX),
        TerminalRows::from(70_000_u32),
    );
    let result = super::terminal_size_or_fallback(Err(std::io::ErrorKind::NotFound.into()), || {
        calls.set(calls.get() + 1);
        super::terminal_size_from_env_values(Some(u32::MAX.to_string()), Some("70000".to_string()))
    });
    assert_eq!(result, Some(expected));
    assert_eq!(
        super::legacy_terminal_columns_rows(expected),
        (u32::MAX, 70_000)
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn terminal_size_query_failure_without_valid_environment_remains_unavailable() {
    let result = super::terminal_size_or_fallback(Err(std::io::ErrorKind::NotFound.into()), || {
        super::terminal_size_from_env_values(Some("0".to_string()), Some("25".to_string()))
    });
    assert_eq!(result, None);
}

/// GNU `init_tty` (term.c:4805-4814): a non-positive ioctl side takes `co`/`li`.
#[test]
fn zero_ioctl_uses_termcap_co_and_li() {
    assert_eq!(
        super::initial_tty_cells_from_ioctl(0, 0, 80, 24),
        Ok((80, 24))
    );
    assert_eq!(
        super::initial_tty_cells_from_ioctl(0, 40, 80, 24),
        Ok((80, 40))
    );
    assert_eq!(
        super::initial_tty_cells_from_ioctl(100, 0, 80, 24),
        Ok((100, 24))
    );
}

/// A positive ioctl side is the terminal's report. Termcap does not replace it.
#[test]
fn positive_ioctl_wins_over_termcap() {
    assert_eq!(
        super::initial_tty_cells_from_ioctl(80, 24, 100, 40),
        Ok((80, 24))
    );
}

/// GNU `init_tty` (`term.c:4466-4470`) selects the fatal text from whether
/// the open itself failed, naming `DEV_TTY` (`keyboard.c:92-94`).
#[test]
fn initial_tty_open_diagnostic_follows_the_fd() {
    #[cfg(windows)]
    {
        assert_eq!(
            super::initial_tty_open_diagnostic(true),
            "Could not open file: CONOUT$"
        );
        assert_eq!(
            super::initial_tty_open_diagnostic(false),
            "Not a tty device: CONOUT$"
        );
    }
    #[cfg(not(windows))]
    {
        assert_eq!(
            super::initial_tty_open_diagnostic(true),
            "Could not open file: /dev/tty"
        );
        assert_eq!(
            super::initial_tty_open_diagnostic(false),
            "Not a tty device: /dev/tty"
        );
    }
}

/// GNU `get_tty_size` stores 0 when `TIOCGWINSZ` fails (`sysdep.c:1403-1404`).
/// A pipe is not a terminal, so the ioctl fails. The result stays `(0, 0)`
/// rather than a size from another source.
#[cfg(unix)]
#[test]
fn a_failing_initial_tty_fd_is_zero() {
    let mut pipes = [0; 2];
    // SAFETY: `pipes` is a two-int buffer the libc `pipe` writes, and both
    // descriptors are closed before return.
    let rc = unsafe { libc::pipe(pipes.as_mut_ptr()) };
    assert_eq!(rc, 0);
    let size = super::winsize_from_fd(pipes[0]);
    unsafe {
        libc::close(pipes[0]);
        libc::close(pipes[1]);
    }
    assert_eq!(size, (0, 0));
}

/// Below 3 after the fallback is the fatal screen, including a missing `tgetnum`.
#[test]
fn screen_below_three_is_too_small() {
    let missing = super::initial_tty_cells_from_ioctl(0, 0, -1, 24).unwrap_err();
    assert_eq!(missing.to_string(), "Screen size -1x24 is too small");

    let both = super::initial_tty_cells_from_ioctl(0, 0, 2, 2).unwrap_err();
    assert_eq!(both.to_string(), "Screen size 2x2 is too small");

    // A positive ioctl below 3 is kept. It is not replaced by a larger `li`.
    let short = super::initial_tty_cells_from_ioctl(80, 2, 80, 24).unwrap_err();
    assert_eq!(short.to_string(), "Screen size 80x2 is too small");
}

#[cfg(unix)]
#[test]
fn subshell_signal_guard_ignores_and_restores_sigint_sigquit_sigterm_sigio() {
    const SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGIO];

    let read_action = |sig: libc::c_int| -> libc::sigaction {
        // SAFETY: `sigaction` is a plain C struct; `sigaction(sig, NULL, &out)`
        // queries the current disposition without modifying it.
        let mut out: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut out) },
            0,
            "query sigaction for signal {sig}"
        );
        out
    };

    let before: Vec<(libc::c_int, libc::sighandler_t)> = SIGNALS
        .iter()
        .map(|&sig| (sig, read_action(sig).sa_sigaction))
        .collect();

    {
        let _guard = super::SubshellSignalGuard::ignore_subshell_signals();
        for sig in SIGNALS {
            assert_eq!(
                read_action(sig).sa_sigaction,
                libc::SIG_IGN,
                "signal {sig} must be SIG_IGN while SubshellSignalGuard is held"
            );
        }
    }

    for (sig, expected) in before {
        assert_eq!(
            read_action(sig).sa_sigaction,
            expected,
            "signal {sig} disposition must be restored when SubshellSignalGuard drops"
        );
    }
}

#[test]
fn windows_vt_mode_helpers_deduplicate_bracketed_paste_when_mode_strings_present() {
    let concat = |chunks: [&[u8]; 3]| -> Vec<u8> { chunks.concat() };
    let count = |haystack: &[u8], needle: &[u8]| -> usize {
        haystack
            .windows(needle.len())
            .filter(|w| *w == needle)
            .count()
    };

    // Without mode strings, the default VT sequences keep bracketed paste.
    let plain_enter = concat(super::tty_vt_enter_chunks(&[]));
    assert_eq!(plain_enter, tty_enter_sequence());
    assert_eq!(count(&plain_enter, b"\x1b[?2004h"), 1);

    let plain_leave = concat(super::tty_vt_leave_chunks(&[]));
    assert_eq!(plain_leave, tty_leave_sequence());
    assert_eq!(count(&plain_leave, b"\x1b[?2004l"), 1);

    // When `xterm.el` already provides bracketed paste in mode strings, each
    // escape is emitted only once, with set strings last and reset strings first.
    let set = b"<SET>\x1b[?2004h<END>";
    let dedup_enter = concat(super::tty_vt_enter_chunks(set));
    assert!(dedup_enter.ends_with(set));
    assert_eq!(count(&dedup_enter, b"\x1b[?2004h"), 1);

    let reset = b"<RESET>\x1b[?2004l<END>";
    let dedup_leave = concat(super::tty_vt_leave_chunks(reset));
    assert!(dedup_leave.starts_with(reset));
    assert_eq!(count(&dedup_leave, b"\x1b[?2004l"), 1);
}

/// Issue #935: Windows console dimensions come from the visible `srWindow`
/// rectangle (`Right - Left + 1`, `Bottom - Top + 1`), never `dwSize`
/// (scrollback height), matching GNU `get_tty_size` (`src/sysdep.c:1429-1430`)
/// and `initialize_w32_display` (`src/w32console.c:1111-1114`).
#[test]
fn console_window_rect_cells_uses_srwindow_viewport_not_buffer_size() {
    // Standard cmd.exe 120x30 viewport at origin.
    assert_eq!(super::console_window_rect_cells(0, 0, 119, 29), (120, 30));
    // Scrolled viewport near the bottom of a 9001-row scrollback buffer.
    assert_eq!(
        super::console_window_rect_cells(0, 8971, 119, 9000),
        (120, 30)
    );
    // Non-zero horizontal and vertical offsets (1x1 single cell).
    assert_eq!(super::console_window_rect_cells(5, 7, 5, 7), (1, 1));
    // Inverted rectangle clamps cleanly to zero on the inverted axis.
    assert_eq!(super::console_window_rect_cells(10, 0, 5, 24), (0, 25));
    assert_eq!(super::console_window_rect_cells(0, 30, 79, 10), (80, 0));
}

/// Issue #935: Windows `initial_tty_startup_cells` skips Unix termcap `co`/`li`
/// (GNU `src/term.c:4710-4815`) and never fails with `-1x-1` when `TERM` is unset.
#[test]
fn windows_initial_tty_cells_skips_termcap_and_rejects_tiny_console() {
    assert_eq!(
        super::windows_initial_tty_cells(120, 30, None, None),
        Ok((120, 30))
    );
    // Positive console dimensions win over COLUMNS/LINES.
    assert_eq!(
        super::windows_initial_tty_cells(92, 27, Some("80".into()), Some("24".into())),
        Ok((92, 27))
    );
    // Only a zero console axis consults COLUMNS/LINES.
    assert_eq!(
        super::windows_initial_tty_cells(0, 30, Some("100".into()), None),
        Ok((100, 30))
    );
    // Tiny real console fails with its real dimensions, never `-1x-1`.
    let tiny = super::windows_initial_tty_cells(2, 24, None, None).unwrap_err();
    assert_eq!(tiny.to_string(), "Screen size 2x24 is too small");
    let zero = super::windows_initial_tty_cells(0, 0, None, None).unwrap_err();
    assert_eq!(zero.to_string(), "Screen size 0x0 is too small");
}

/// Issue #935 Linux/Unix invariance row: Unix startup keeps ioctl + termcap
/// `co`/`li` semantics unchanged, including `-1x-1` when both are absent.
#[cfg(unix)]
#[test]
fn unix_initial_tty_startup_keeps_ioctl_and_termcap_fallback_unchanged() {
    let missing_both = super::initial_tty_cells_from_ioctl(0, 0, -1, -1).unwrap_err();
    assert_eq!(missing_both.to_string(), "Screen size -1x-1 is too small");
    assert_eq!(
        super::initial_tty_open_diagnostic(true),
        "Could not open file: /dev/tty"
    );
    assert_eq!(super::default_controlling_tty_name(), "/dev/tty");
}

#[test]
fn windows_terminal_type_matches_gnu_dispnew_w32console() {
    assert_eq!(super::windows_terminal_type(), "w32console");
    #[cfg(windows)]
    assert_eq!(super::detect_tty_type().as_deref(), Some("w32console"));
}
