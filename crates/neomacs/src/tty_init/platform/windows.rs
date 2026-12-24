use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;

use super::super::{InitialTtySizeError, windows_initial_tty_cells, windows_terminal_type};

pub(in super::super) fn detect_tty_attribute_capabilities() -> TtyAttributeCapabilities {
    super::super::super::tty_output::windows::attributes()
}

pub(in super::super) fn detect_tty_type() -> Option<String> {
    Some(windows_terminal_type().to_string())
}

/// Initial Windows console VT/attribute snapshot read from the live console
/// session before entering raw mode (`src/w32console.c:1034-1038`, `:1082-1084`).
pub(in super::super) fn initialize_w32_console_state(
    evaluator: &mut neovm_core::emacs_core::eval::Context,
) {
    if let Some(snapshot) = super::super::super::tty_output::windows::console_init_snapshot() {
        neovm_core::emacs_core::terminal::w32console::configure_w32_console_state(
            snapshot.vt_mode,
            snapshot.initial_attributes,
        );
        evaluator.set_variable(
            "w32--terminal-is-conhost",
            neovm_core::emacs_core::value::Value::bool_val(snapshot.is_conhost),
        );
    }
}

pub(in super::super) fn detect_tty_erase_char() -> Option<u8> {
    None
}

pub(in super::super) fn detect_baud_rate() -> i64 {
    // GNU `init_tty` (`src/term.c:4741`) sets `baud_rate = 19200` on
    // Windows consoles (`WINDOWSNT`).
    19200
}

pub(in super::super) fn initial_tty_open_diagnostic(open_failed: bool) -> &'static str {
    if open_failed {
        "Could not open file: CONOUT$"
    } else {
        "Not a tty device: CONOUT$"
    }
}

pub(in super::super) fn initial_tty_open_failure() -> Option<&'static str> {
    if super::super::super::tty_output::windows::console_window_size_cells().is_ok() {
        None
    } else {
        Some(initial_tty_open_diagnostic(true))
    }
}

pub(in super::super) fn initial_tty_winsize_cells() -> (u32, u32) {
    super::super::super::tty_output::windows::console_window_size_cells().unwrap_or((0, 0))
}

pub(in super::super) fn initial_tty_startup_cells() -> Result<(u32, u32), InitialTtySizeError> {
    let (console_cols, console_rows) = initial_tty_winsize_cells();
    windows_initial_tty_cells(
        console_cols,
        console_rows,
        std::env::var("COLUMNS").ok(),
        std::env::var("LINES").ok(),
    )
}

pub(in super::super) fn tty_check_terminal_powerful_enough() -> Result<(), String> {
    super::super::super::tty_output::windows::check()
}

pub(in super::super) fn write_primary_enter(set_strings: &[u8]) -> std::io::Result<()> {
    super::super::super::tty_output::windows::enter_with(set_strings)
}

pub(in super::super) fn write_primary_leave(reset_strings: &[u8]) {
    if let Err(error) = super::super::super::tty_output::windows::leave_with(reset_strings) {
        tracing::warn!(%error, "could not restore console output");
    }
}

pub(in super::super) fn stuff_tty_input(_stuff: &[u8]) {}

pub(in super::super) struct SubshellSignalGuard;

impl SubshellSignalGuard {
    pub(in super::super) fn ignore_subshell_signals() -> Self {
        Self
    }
}

pub(in super::super) fn send_suspend_signal() {}
