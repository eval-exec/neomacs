use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;

use super::super::{
    InitialTtySizeError, initial_tty_cells_from_ioctl, query_terminal_size_cells,
    reported_tty_dimension, tty_attribute_capabilities,
};

pub(in super::super) fn detect_tty_attribute_capabilities() -> TtyAttributeCapabilities {
    tty_attribute_capabilities(
        &std::env::var("COLORTERM").unwrap_or_default(),
        &std::env::var("TERM").unwrap_or_default(),
        super::super::super::terminal_capabilities::open_terminal_capability_database,
    )
}

pub(in super::super) fn detect_tty_type() -> Option<String> {
    std::env::var("TERM").ok().filter(|value| !value.is_empty())
}

pub(in super::super) fn detect_tty_erase_char() -> Option<u8> {
    None
}

pub(in super::super) fn detect_baud_rate() -> i64 {
    9600
}

#[cfg(test)]
pub(in super::super) fn initial_tty_open_diagnostic(open_failed: bool) -> &'static str {
    if open_failed {
        "Could not open file: /dev/tty"
    } else {
        "Not a tty device: /dev/tty"
    }
}

pub(in super::super) fn initial_tty_open_failure() -> Option<&'static str> {
    None
}

pub(in super::super) fn initial_tty_winsize_cells() -> (u32, u32) {
    (0, 0)
}

pub(in super::super) fn initial_tty_startup_cells() -> Result<(u32, u32), InitialTtySizeError> {
    let (ioctl_cols, ioctl_rows) = initial_tty_winsize_cells();
    let ioctl_cols = reported_tty_dimension(ioctl_cols);
    let ioctl_rows = reported_tty_dimension(ioctl_rows);
    let (co, li) = if ioctl_cols <= 0 || ioctl_rows <= 0 {
        termcap_co_li()
    } else {
        (0, 0)
    };
    initial_tty_cells_from_ioctl(ioctl_cols, ioctl_rows, co, li)
}

fn termcap_co_li() -> (i32, i32) {
    let Some(term) = detect_tty_type() else {
        return (-1, -1);
    };
    let Ok(database) = neomacs_terminfo::Database::load(
        &term,
        &[
            neomacs_terminfo::Query::TermcapNumber("co"),
            neomacs_terminfo::Query::TermcapNumber("li"),
        ],
    ) else {
        return (-1, -1);
    };
    (
        database.termcap_number("co").unwrap_or(-1),
        database.termcap_number("li").unwrap_or(-1),
    )
}

pub(in super::super) fn tty_check_terminal_powerful_enough() -> Result<(), String> {
    super::super::super::tty_output::primary().map(|_| ())
}

pub(in super::super) fn write_primary_enter(set_strings: &[u8]) -> std::io::Result<()> {
    super::super::super::tty_output::primary()
        .map_err(std::io::Error::other)
        .and_then(|caps| {
            let mut stdout = std::io::stdout();
            let (_, height) = query_terminal_size_cells().unwrap_or((80, 24));
            caps.enter_with(height as usize, set_strings)
                .write_to(&mut stdout, caps)
        })
}

pub(in super::super) fn write_primary_leave(reset_strings: &[u8]) {
    if let Ok(caps) = super::super::super::tty_output::primary() {
        let mut stdout = std::io::stdout();
        let _ = caps.leave_with(reset_strings).write_to(&mut stdout, caps);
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
