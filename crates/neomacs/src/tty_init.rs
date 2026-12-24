//! TTY terminal detection, color/background sensing, and raw-mode lifecycle.
//!
//! Mirrors GNU Emacs `src/term.c` (`init_tty`, `tty_default_color_cells`,
//! `tty_default_color_mode`) and the environment probing that normally lives in
//! `init_display_interactive` (`src/dispnew.c`).
//!
//! Raw input uses crossterm. Output uses native terminfo capabilities on Unix
//! and negotiated VT or native screen buffers on Windows.

#[cfg(test)]
use super::terminal_capabilities::StringCapability;
#[cfg(any(not(windows), test))]
use super::terminal_capabilities::TerminalCapabilityDatabase;
use super::{FrontendKind, StartupOptions};
use std::fmt;

use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;
use neomacs_display_runtime::tty_input::{
    TerminalCellSize, TerminalColumns, TerminalRows, TerminalSizeQuery,
};
use neovm_core::emacs_core::terminal::pure::TerminalRuntimeConfig;

mod platform;

#[cfg(test)]
use self::platform::SubshellSignalGuard;
#[cfg(windows)]
pub(crate) use self::platform::initialize_w32_console_state;
#[cfg(all(test, unix))]
use self::platform::winsize_from_fd;

/// Return a TTY terminal runtime configuration for interactive sessions.
///
/// ONE resolution, used for everything: `TN_max_colors` is part of the
/// capability record (GNU reads it inside `init_tty`'s `op` gate), so the
/// number Lisp gets from `tty-display-color-cells` and the number the writer
/// gates its colour emission on cannot be two different answers.
pub fn detect_tty_runtime(startup: &StartupOptions) -> TerminalRuntimeConfig {
    TerminalRuntimeConfig::interactive(detect_tty_type(), detect_tty_attribute_capabilities())
        .with_name(detect_tty_name(startup))
        .into()
}

/// What this terminal can render, from its terminfo entry -- the capabilities GNU
/// reads in `init_tty`, INCLUDING `TN_max_colors`.
///
/// ONE resolution point: the answer goes both to the terminal runtime, where
/// `display-supports-face-attributes-p` and `tty-display-color-cells` read it
/// (GNU `tty_capable_p`, `Ftty_display_color_cells`), and to the renderer,
/// which emits from it (GNU `turn_on_face`). Unix live startup separately
/// requires a readable terminal description. The pure resolver retains its
/// fallback for callers that inspect capabilities before that check.
pub fn detect_tty_attribute_capabilities() -> TtyAttributeCapabilities {
    platform::detect_tty_attribute_capabilities()
}

/// The rule itself, over an injected terminal database, so it can be measured
/// against a terminfo entry this machine may not have installed.
///
/// Before ledger 193 the colour COUNT was answered here by a rule of its own
/// -- `COLORTERM` first, then `Co`, then a guess from the TERM name -- and the
/// resolved record's own `Co` was overwritten with it one line later.  Neither
/// answer was GNU's: GNU reads `Co` INSIDE the `op` gate and promotes it to
/// 16777216 through four arms, and its `COLORTERM` test is an exact
/// `strcasecmp (bg, "truecolor")` in the LAST of those arms
/// (src/term.c:4602-4674).
#[cfg(any(not(windows), test))]
pub(crate) fn tty_attribute_capabilities(
    colorterm: &str,
    term: &str,
    open: impl FnOnce(&str) -> Option<Box<dyn TerminalCapabilityDatabase>>,
) -> TtyAttributeCapabilities {
    if term.is_empty() {
        // GNU refuses to start at all here: "Please set the environment
        // variable TERM" (src/term.c:4874-4877). Live startup now does too;
        // inspection before that check answers no colors.
        return TtyAttributeCapabilities::full_with_color_cells(0);
    }
    if let Some(mut database) = open(term) {
        return super::terminal_capabilities::resolve_tty_attribute_capabilities(
            database.as_mut(),
            colorterm,
        );
    }
    tracing::debug!("no terminfo entry for TERM; guessing color cells from the name");
    // GNU exits here too ("Terminal type %s is not defined", src/term.c:4880).
    // The name heuristic survives only for this state, and it is the count
    // that belongs to `TtyColorSource::NoDatabase`'s fixed ANSI writer -- never
    // a second answer beside a resolved one.
    let guessed = if term.to_ascii_lowercase().contains("256color") {
        256
    } else {
        8
    };
    TtyAttributeCapabilities::full_with_color_cells(guessed)
}

/// GNU `TN_max_colors` for this terminal.
///
/// A named reading of [`detect_tty_attribute_capabilities`] rather than a rule
/// of its own, which is the whole of ledger 193's item 2.
pub fn detect_tty_color_cells() -> i64 {
    detect_tty_attribute_capabilities().color_cells()
}

/// Terminal type for the initial interactive TTY frame.
///
/// Mirrors GNU `init_display` (`src/dispnew.c:7322-7326`): on MS-Windows
/// (`WINDOWSNT`), `terminal_type` is unconditionally `"w32console"` so
/// `tty-run-terminal-initialization` loads `lisp/term/w32console.el`; on
/// Unix, `terminal_type` comes from `TERM`.
pub fn detect_tty_type() -> Option<String> {
    platform::detect_tty_type()
}

/// GNU `dispnew.c:7323` terminal type string on `WINDOWSNT`.
#[cfg(any(windows, test))]
pub(crate) fn windows_terminal_type() -> &'static str {
    "w32console"
}

/// Detect the update-planner capabilities for the connected terminal.
///
/// Unlike the attribute fallback above (where over-claiming merely styles
/// text a dumb terminal ignores), over-claiming a planner capability emits
/// scroll/shift bytes an unknown terminal may not implement while the
/// screen model assumes it did — permanent corruption. An unset TERM or
/// unreadable terminfo therefore falls to the conservative floor.
pub fn detect_term_caps() -> neomacs_display_runtime::backend::tty::rif::TermCaps {
    detect_tty_type()
        .and_then(|term| super::terminal_capabilities::term_caps_for_term(&term))
        .unwrap_or_else(|| {
            tracing::debug!("no terminfo entry for TERM; refusing planner optimizations");
            neomacs_display_runtime::backend::tty::rif::TermCaps::unknown_terminal()
        })
}

pub(crate) fn default_controlling_tty_name() -> &'static str {
    neovm_core::emacs_core::terminal::pure::CONTROLLING_DEV_TTY_NAME
}

pub fn detect_tty_name(_startup: &StartupOptions) -> String {
    default_controlling_tty_name().to_string()
}

// ── Erase character (GNU `init_sys_modes`, src/sysdep.c) ─────────────────

/// The `tty-erase-char` value for a detected ERASE byte.
///
/// GNU's `init_sys_modes` (src/sysdep.c:1112) starts `Vtty_erase_char` at
/// `Qnil` and assigns `tty.main.c_cc[VERASE]` (src/sysdep.c:1130) only once it
/// has a live tty, so off a terminal the variable stays nil rather than
/// becoming a number. That distinction is load-bearing:
/// `normal-erase-is-backspace-setup-frame` (lisp/simple.el) enables the mode
/// when `(eq tty-erase-char ?\^H)`, which then `key-translate`s C-h to DEL so
/// Backspace deletes instead of opening the help prefix.
pub fn tty_erase_char_value(erase: Option<u8>) -> neovm_core::emacs_core::value::Value {
    use neovm_core::emacs_core::value::Value;
    erase.map_or(Value::NIL, |byte| Value::fixnum(i64::from(byte)))
}

/// Read the terminal's ERASE character, as GNU does from the saved original
/// termios (`emacs_get_tty` into `tty_out->old_tty`, then `c_cc[VERASE]`).
///
/// Must be called before raw mode is entered, so the answer describes the
/// terminal the user configured with stty rather than the modes we impose.
pub fn detect_tty_erase_char() -> Option<u8> {
    platform::detect_tty_erase_char()
}

/// GNU `init_baud_rate` (`src/sysdep.c:413-437`), for the interactive tty case.
///
/// `init_tty` calls it with the terminal's input descriptor
/// (`src/term.c:4755`, `4923`), so this must run while stdin still describes
/// the user's terminal -- before raw mode, like `detect_tty_erase_char`.
/// GNU reads `cfgetospeed` from the termios, indexes `baud_convert`, falls back
/// to 9600 for a speed code past the end of the table, and substitutes 1200 for
/// a zero result (a hung-up line).
///
/// The `noninteractive` arm of GNU's function is deliberately not ported: under
/// `--batch` GNU never creates a tty terminal, so `init_baud_rate` is never
/// reached at all and `baud-rate` keeps the C global's 0.  Calling this only
/// from the live-tty path is what reproduces that.
pub fn detect_baud_rate() -> i64 {
    platform::detect_baud_rate()
}

/// Detect the terminal's background brightness for GNU's `background-mode'
/// TERMINAL parameter (`frame-terminal-default-bg-mode', lisp/frame.el:1588).
///
/// FOUND AND NOT FIXED (DIVERGENCES.md 157): `COLORFGBG' appears nowhere in GNU.
/// GNU's own default is `light' for a `tty-type' matching
/// "^\\(xterm\\|rxvt\\|dtterm\\|eterm\\)" and `dark' otherwise
/// (`frame--current-background-mode', lisp/frame.el:1505-1524), refined only by
/// an actual OSC-11 reply (`xterm--set-background-mode',
/// lisp/term/xterm.el:1309).  157 moved this value onto GNU's channel -- the
/// terminal parameter, so the FRAME parameter is derived by GNU's Lisp -- but
/// the heuristic itself still diverges and belongs to a later entry.
pub fn detect_tty_background_mode() -> &'static str {
    let Some(colorfgbg) = std::env::var("COLORFGBG").ok() else {
        return "dark";
    };
    let Some(background) = colorfgbg
        .split(';')
        .next_back()
        .and_then(|value| value.parse::<i32>().ok())
    else {
        return "dark";
    };

    if (7..=15).contains(&background) {
        "light"
    } else {
        "dark"
    }
}

// ── Terminal size ─────────────────────────────────────────────────────────

fn parse_positive_u32(value: Option<String>) -> Option<u32> {
    value
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value > 0)
}

fn terminal_size_from_env_values(
    columns: Option<String>,
    lines: Option<String>,
) -> Option<TerminalCellSize> {
    let cols = parse_positive_u32(columns)?;
    let rows = parse_positive_u32(lines)?;
    Some(TerminalCellSize::new(
        TerminalColumns::from(cols),
        TerminalRows::from(rows),
    ))
}

fn terminal_size_from_env() -> Option<TerminalCellSize> {
    terminal_size_from_env_values(std::env::var("COLUMNS").ok(), std::env::var("LINES").ok())
}

/// Query the terminal size, retaining the legacy tuple boundary for callers.
/// Falls back to positive COLUMNS/LINES values after native/platform failure.
pub fn query_terminal_size_cells() -> Option<(u32, u32)> {
    query_terminal_size_cells_with(&TerminalSizeQuery::new()).map(legacy_terminal_columns_rows)
}

/// GNU `init_tty` picks this text when the controlling terminal cannot be
/// used (`term.c:4464-4470`). `open_failed` is `fd < 0`. The other arm is an
/// fd that opened and then failed `isatty`. `name` is `DEV_TTY`: `"/dev/tty"`
/// on Unix (`keyboard.c:94`) and `"CONOUT$"` on Windows (`keyboard.c:92`).
/// The initial terminal passes `must_succeed`, so `vfatal` prints `emacs: `
/// and this string.
#[cfg(test)]
pub(crate) fn initial_tty_open_diagnostic(open_failed: bool) -> &'static str {
    platform::initial_tty_open_diagnostic(open_failed)
}

/// `None` when the controlling terminal opened and is a usable console/tty.
///
/// GNU's initial terminal is `init_tty` with a null name, so it opens
/// `dev_tty` and fatals on failure (`term.c:4404-4470`, `w32console.c:1075-1081`).
/// A later `make-terminal-frame` does not use this check.
pub(crate) fn initial_tty_open_failure() -> Option<&'static str> {
    platform::initial_tty_open_failure()
}

/// Convert a Windows `CONSOLE_SCREEN_BUFFER_INFO.srWindow` rectangle
/// (`left`, `top`, `right`, `bottom`) into visible character cells, matching
/// GNU `get_tty_size` (`src/sysdep.c:1424-1434`) and `initialize_w32_display`
/// (`src/w32console.c:1111-1114`).
///
/// Uses the visible console window rectangle (`srWindow`), never the scrollback
/// buffer dimensions (`dwSize`). An inverted or empty rectangle yields `0` on
/// that axis.
#[cfg(any(windows, test))]
pub(crate) fn console_window_rect_cells(
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
) -> (u32, u32) {
    let cols = i32::from(right) - i32::from(left) + 1;
    let rows = i32::from(bottom) - i32::from(top) + 1;
    (
        u32::try_from(cols).unwrap_or(0),
        u32::try_from(rows).unwrap_or(0),
    )
}

/// Winsize for a root `make-terminal-frame` on the initial terminal.
///
/// GNU `get_tty_size` (`src/sysdep.c:1396-1434`) performs one `TIOCGWINSZ` on
/// Unix (`/dev/tty`) and `GetConsoleScreenBufferInfo` (`srWindow` rectangle)
/// on Windows. Failure and a successful 0×0 are both `(0, 0)`. There is no
/// `tput` fallback. The frame clamp turns that into a live frame.
pub fn initial_tty_winsize_cells() -> (u32, u32) {
    platform::initial_tty_winsize_cells()
}

/// GNU `init_tty` refuses this screen (`term.c:4810-4814`, `vfatal` at 4936).
///
/// `cols` and `rows` are the signed sizes after the `co`/`li` fallback, in
/// that order. `tgetnum` returns -1 when the capability is missing, and the
/// message prints that value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InitialTtySizeError {
    cols: i32,
    rows: i32,
}

impl fmt::Display for InitialTtySizeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Screen size {}x{} is too small",
            self.cols, self.rows
        )
    }
}

/// Initial-terminal cells from an ioctl report and termcap `co`/`li`.
///
/// GNU `init_tty` (`term.c:4800-4814`) keeps a positive ioctl side and, only
/// when that side is `<= 0`, replaces it with `tgetnum("co")` or
/// `tgetnum("li")`. Either side below 3 is fatal. This is the initial frame
/// only. `make-terminal-frame` keeps [`initial_tty_winsize_cells`], including
/// a raw `(0, 0)`.
#[cfg(any(not(windows), test))]
pub(crate) fn initial_tty_cells_from_ioctl(
    ioctl_cols: i32,
    ioctl_rows: i32,
    co: i32,
    li: i32,
) -> Result<(u32, u32), InitialTtySizeError> {
    let cols = if ioctl_cols > 0 { ioctl_cols } else { co };
    let rows = if ioctl_rows > 0 { ioctl_rows } else { li };
    if cols < 3 || rows < 3 {
        return Err(InitialTtySizeError { cols, rows });
    }
    Ok((
        u32::try_from(cols).unwrap_or(u32::MAX),
        u32::try_from(rows).unwrap_or(u32::MAX),
    ))
}

/// Initial-terminal cells on Windows, where GNU `init_tty` skips termcap
/// (`src/term.c:4710-4815`, `#ifndef DOS_NT`) and reads the console viewport
/// via `GetConsoleScreenBufferInfo` (`src/w32console.c:1040-1114`).
///
/// A positive console dimension wins; only a zero dimension falls back to a
/// positive `COLUMNS`/`LINES` environment override. Neither side ever falls
/// back to termcap `-1`. Either side below 3 is rejected as too small.
#[cfg(any(windows, test))]
pub(crate) fn windows_initial_tty_cells(
    console_cols: u32,
    console_rows: u32,
    env_columns: Option<String>,
    env_lines: Option<String>,
) -> Result<(u32, u32), InitialTtySizeError> {
    let cols = if console_cols > 0 {
        reported_tty_dimension(console_cols)
    } else {
        parse_positive_u32(env_columns).map_or(0, reported_tty_dimension)
    };
    let rows = if console_rows > 0 {
        reported_tty_dimension(console_rows)
    } else {
        parse_positive_u32(env_lines).map_or(0, reported_tty_dimension)
    };
    if cols < 3 || rows < 3 {
        return Err(InitialTtySizeError { cols, rows });
    }
    Ok((
        u32::try_from(cols).unwrap_or(u32::MAX),
        u32::try_from(rows).unwrap_or(u32::MAX),
    ))
}

/// Size of the initial interactive terminal.
///
/// On Unix, a positive ioctl wins, so an 80×24 pty stays 80×24; a non-positive
/// side reads `co` or `li` through neomacs-terminfo (`tgetnum`), where a
/// missing number is -1 and fails the 3×3 check.
///
/// On Windows, GNU `init_tty` (`src/term.c:4710-4815`) skips termcap and reads
/// the console `srWindow` viewport via `GetConsoleScreenBufferInfo`.
pub(crate) fn initial_tty_startup_cells() -> Result<(u32, u32), InitialTtySizeError> {
    platform::initial_tty_startup_cells()
}

fn reported_tty_dimension(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn legacy_terminal_columns_rows(size: TerminalCellSize) -> (u32, u32) {
    (u32::from(size.columns()), u32::from(size.rows()))
}

/// Query an existing resource without caching the returned dimensions.
pub(crate) fn query_terminal_size_cells_with(
    query: &TerminalSizeQuery,
) -> Option<TerminalCellSize> {
    terminal_size_or_fallback(query.query(), terminal_size_from_env)
}

fn terminal_size_or_fallback(
    query_result: std::io::Result<TerminalCellSize>,
    fallback: impl FnOnce() -> Option<TerminalCellSize>,
) -> Option<TerminalCellSize> {
    query_result.ok().or_else(fallback)
}

// ── TTY terminal lifecycle (raw mode, alt screen) ────────────────────────

/// GNU's init_tty refusal (term.c:4881): before touching terminal modes,
/// verify the terminal can position the cursor. Returns the diagnostic to
/// print (and exit with) when it cannot; checked here, while stdout is
/// still cooked and no alternate-screen byte has been written.
pub fn tty_check_terminal_powerful_enough() -> Result<(), String> {
    platform::tty_check_terminal_powerful_enough()
}

/// Bytes that enter the GNU-compatible interactive TTY state.
#[cfg(any(windows, test))]
pub(crate) fn tty_enter_sequence() -> &'static [u8] {
    // GNU's TTY startup enables the terminal modes its input decoder relies
    // on: application keypad, application cursor keys, and bracketed paste.
    // Keep the inverse sequence in `tty_leave_sequence` so shell state is
    // restored even though the modes do not affect painted cells directly.
    b"\x1b[?1049h\x1b=\x1b[?1h\x1b[?2004h\x1b[?25l\x1b[2J"
}

/// Bytes that restore the terminal state owned by the invoking shell.
#[cfg(any(windows, test))]
pub(crate) fn tty_leave_sequence() -> &'static [u8] {
    b"\x1b[0m\x1b[?25h\x1b[?2004l\x1b[?1l\x1b>\x1b[?1049l"
}

/// Ordered byte chunks for entering Windows VT mode with `tty-mode-set-strings`
/// emitted last, suppressing the hardcoded `\x1b[?2004h` when `set_strings`
/// already enables bracketed paste (e.g. via `lisp/term/xterm.el`).
#[cfg(any(windows, test))]
pub(crate) fn tty_vt_enter_chunks<'a>(set_strings: &'a [u8]) -> [&'a [u8]; 3] {
    let enter = tty_enter_sequence();
    let bp_enable = b"\x1b[?2004h";
    if set_strings.windows(bp_enable.len()).any(|w| w == bp_enable)
        && let Some(pos) = enter.windows(bp_enable.len()).position(|w| w == bp_enable)
    {
        [&enter[..pos], &enter[pos + bp_enable.len()..], set_strings]
    } else {
        [enter, b"", set_strings]
    }
}

/// Ordered byte chunks for leaving Windows VT mode with `tty-mode-reset-strings`
/// emitted first, suppressing the hardcoded `\x1b[?2004l` when `reset_strings`
/// already disables bracketed paste (e.g. via `lisp/term/xterm.el`).
#[cfg(any(windows, test))]
pub(crate) fn tty_vt_leave_chunks<'a>(reset_strings: &'a [u8]) -> [&'a [u8]; 3] {
    let leave = tty_leave_sequence();
    let bp_disable = b"\x1b[?2004l";
    if reset_strings
        .windows(bp_disable.len())
        .any(|w| w == bp_disable)
        && let Some(pos) = leave
            .windows(bp_disable.len())
            .position(|w| w == bp_disable)
    {
        [
            reset_strings,
            &leave[..pos],
            &leave[pos + bp_disable.len()..],
        ]
    } else {
        [reset_strings, leave, b""]
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryTtyState {
    Uninitialized = 0,
    Active = 1,
    Suspended = 2,
}

impl PrimaryTtyState {
    fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Uninitialized,
            1 => Self::Active,
            2 => Self::Suspended,
            other => unreachable!("invalid PrimaryTtyState discriminant: {other}"),
        }
    }
}

struct AtomicPrimaryTtyState(std::sync::atomic::AtomicU8);

impl AtomicPrimaryTtyState {
    const fn new(initial: PrimaryTtyState) -> Self {
        Self(std::sync::atomic::AtomicU8::new(initial as u8))
    }

    fn load(&self, ordering: std::sync::atomic::Ordering) -> PrimaryTtyState {
        PrimaryTtyState::from_u8(self.0.load(ordering))
    }

    fn store(&self, state: PrimaryTtyState, ordering: std::sync::atomic::Ordering) {
        self.0.store(state as u8, ordering);
    }

    fn swap(
        &self,
        state: PrimaryTtyState,
        ordering: std::sync::atomic::Ordering,
    ) -> PrimaryTtyState {
        PrimaryTtyState::from_u8(self.0.swap(state as u8, ordering))
    }

    fn compare_exchange(
        &self,
        current: PrimaryTtyState,
        new: PrimaryTtyState,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> Result<PrimaryTtyState, PrimaryTtyState> {
        self.0
            .compare_exchange(current as u8, new as u8, success, failure)
            .map(PrimaryTtyState::from_u8)
            .map_err(PrimaryTtyState::from_u8)
    }
}

static PRIMARY_TTY_STATE: AtomicPrimaryTtyState =
    AtomicPrimaryTtyState::new(PrimaryTtyState::Uninitialized);

/// Whether the primary interactive TTY is currently active (entered and not suspended).
pub fn is_primary_tty_active() -> bool {
    PRIMARY_TTY_STATE.load(std::sync::atomic::Ordering::Acquire) == PrimaryTtyState::Active
}

fn write_primary_enter(set_strings: &[u8]) -> std::io::Result<()> {
    platform::write_primary_enter(set_strings)
}

fn write_primary_leave(reset_strings: &[u8]) {
    platform::write_primary_leave(reset_strings)
}

/// Set up the terminal for the TtyRif direct-rendering path:
/// raw mode, alternate screen buffer, GNU input modes, hidden cursor.
pub fn tty_init_terminal() -> Result<(), String> {
    // Register what this terminal can render, as GNU does in `init_tty`: the
    // terminfo attribute strings (`sitm`, `smul`, `Smulx`, `bold`, `dim`, `smxx`,
    // `ncv`) plus the color depth. The renderer then emits an attribute only when
    // the terminal has it, with GNU's fallbacks -- and the `-nw` face colors are
    // downsampled to a palette the terminal can render instead of always emitting
    // 24-bit truecolor (issue #154).
    //
    // Same record the terminal runtime carries (see
    // `detect_tty_attribute_capabilities`), so the predicate and the renderer
    // cannot disagree about what this terminal can do.
    neomacs_display_runtime::backend::tty::rif::set_capabilities(
        detect_tty_attribute_capabilities(),
    );

    crossterm::terminal::enable_raw_mode().map_err(|error| error.to_string())?;
    PRIMARY_TTY_STATE.store(
        PrimaryTtyState::Active,
        std::sync::atomic::Ordering::Release,
    );
    if let Err(error) = write_primary_enter(&[]) {
        tty_shutdown_terminal();
        return Err(format!("could not initialize TTY output: {error}"));
    }
    tracing::info!("TTY terminal initialized");
    Ok(())
}

/// Temporarily restore the primary TTY for `suspend-tty` / `suspend-emacs`,
/// emitting `tty-mode-reset-strings` first as in GNU `tty_reset_terminal_modes`.
pub fn tty_suspend_terminal(reset_strings: &[u8]) {
    if PRIMARY_TTY_STATE
        .compare_exchange(
            PrimaryTtyState::Active,
            PrimaryTtyState::Suspended,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }
    write_primary_leave(reset_strings);
    if let Err(e) = crossterm::terminal::disable_raw_mode() {
        tracing::warn!("tty_suspend_terminal: disable_raw_mode failed: {}", e);
    }
}

/// Re-enter raw mode and terminal modes for `resume-tty` / `suspend-emacs`
/// resume, emitting `tty-mode-set-strings` last as in GNU `tty_set_terminal_modes`.
pub fn tty_resume_terminal(set_strings: &[u8]) -> Result<(), String> {
    if PRIMARY_TTY_STATE
        .compare_exchange(
            PrimaryTtyState::Suspended,
            PrimaryTtyState::Active,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return Ok(());
    }
    if let Err(error) = crossterm::terminal::enable_raw_mode() {
        PRIMARY_TTY_STATE.store(
            PrimaryTtyState::Suspended,
            std::sync::atomic::Ordering::Release,
        );
        return Err(format!("could not re-enable TTY raw mode: {error}"));
    }
    if let Err(error) = write_primary_enter(set_strings) {
        tty_suspend_terminal(&[]);
        return Err(format!("could not resume TTY output: {error}"));
    }
    Ok(())
}

/// Stop the process group with `SIGTSTP`, or spawn `$SHELL` when
/// `cannot_suspend` is set, after the primary interactive TTY has been
/// suspended (GNU `sys_suspend` / `sys_subshell`, `src/sysdep.c:629-754`).
pub fn tty_sys_suspend(
    stuffstring: Option<&[u8]>,
    cannot_suspend: bool,
    cwd: Option<&std::path::Path>,
) -> Result<(), String> {
    if PRIMARY_TTY_STATE.load(std::sync::atomic::Ordering::Acquire) != PrimaryTtyState::Suspended {
        return Ok(());
    }
    if let Some(stuff) = stuffstring {
        platform::stuff_tty_input(stuff);
    }

    if cannot_suspend {
        let shell = std::env::var_os("SHELL")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| std::ffi::OsString::from("sh"));
        let mut command = std::process::Command::new(&shell);
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        let mut child = command
            .spawn()
            .map_err(|_| "Can't spawn subshell".to_owned())?;
        let _signal_guard = platform::SubshellSignalGuard::ignore_subshell_signals();
        return child
            .wait()
            .map(|_| ())
            .map_err(|_| "Can't spawn subshell".to_owned());
    }
    platform::send_suspend_signal();
    Ok(())
}

/// Restore the terminal to its original state: show cursor, leave alt screen,
/// reset SGR, disable raw mode.
pub fn tty_shutdown_terminal() {
    tty_shutdown_terminal_with(&[]);
}

/// Restore the primary TTY on exit or `delete-terminal`, emitting
/// `tty-mode-reset-strings` first when the terminal is still active.
pub fn tty_shutdown_terminal_with(reset_strings: &[u8]) {
    let previous = PRIMARY_TTY_STATE.swap(
        PrimaryTtyState::Uninitialized,
        std::sync::atomic::Ordering::AcqRel,
    );
    if previous != PrimaryTtyState::Active {
        return;
    }
    write_primary_leave(reset_strings);

    // Restore raw mode
    if let Err(e) = crossterm::terminal::disable_raw_mode() {
        tracing::warn!("tty_shutdown_terminal: disable_raw_mode failed: {}", e);
    } else {
        tracing::info!("TTY terminal restored");
    }
}

/// Returns `true` when the session is an interactive TTY (not batch and
/// not a GUI frontend).
pub fn should_enable_live_tty_io(startup: &StartupOptions) -> bool {
    startup.frontend == FrontendKind::Tty && !startup.noninteractive && startup.daemon.is_none()
}

/// GNU `init_display` returns before `init_tty` when `IS_DAEMON`
/// (`dispnew.c:7222-7237`). The initial `/dev/tty` open, winsize, and
/// termcap `co`/`li` check are that `init_tty` path (`term.c:4464-4470`,
/// `4800-4814`). `--daemon` and `--fg-daemon` both skip it. Batch does too.
pub(crate) fn initial_tty_fatal_checks_apply(noninteractive: bool, daemon: bool) -> bool {
    !noninteractive && !daemon
}

#[cfg(test)]
#[path = "tests/tty_init_test.rs"]
mod tty_init_test;
