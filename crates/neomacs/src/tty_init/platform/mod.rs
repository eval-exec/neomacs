//! Platform abstraction layer for TTY detection, initial console checks, and
//! primary TTY enter/leave/suspend lifecycles.

std::cfg_select! {
    unix => {
        mod unix;
        #[cfg(test)]
        pub(super) use self::unix::{initial_tty_open_diagnostic, winsize_from_fd};
        pub(super) use self::unix::{
            SubshellSignalGuard, detect_baud_rate, detect_tty_attribute_capabilities,
            detect_tty_erase_char, detect_tty_type, initial_tty_open_failure,
            initial_tty_startup_cells, initial_tty_winsize_cells, send_suspend_signal,
            stuff_tty_input, tty_check_terminal_powerful_enough, write_primary_enter,
            write_primary_leave,
        };
    }
    windows => {
        mod windows;
        #[cfg(test)]
        pub(super) use self::windows::initial_tty_open_diagnostic;
        pub(crate) use self::windows::initialize_w32_console_state;
        pub(super) use self::windows::{
            SubshellSignalGuard, detect_baud_rate, detect_tty_attribute_capabilities,
            detect_tty_erase_char, detect_tty_type, initial_tty_open_failure,
            initial_tty_startup_cells, initial_tty_winsize_cells, send_suspend_signal,
            stuff_tty_input, tty_check_terminal_powerful_enough, write_primary_enter,
            write_primary_leave,
        };
    }
    _ => {
        mod unsupported;
        #[cfg(test)]
        pub(super) use self::unsupported::initial_tty_open_diagnostic;
        pub(super) use self::unsupported::{
            SubshellSignalGuard, detect_baud_rate, detect_tty_attribute_capabilities,
            detect_tty_erase_char, detect_tty_type, initial_tty_open_failure,
            initial_tty_startup_cells, initial_tty_winsize_cells, send_suspend_signal,
            stuff_tty_input, tty_check_terminal_powerful_enough, write_primary_enter,
            write_primary_leave,
        };
    }
}
