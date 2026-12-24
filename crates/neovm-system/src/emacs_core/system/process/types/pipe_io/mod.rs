//! Platform abstraction for child pipe and serial output I/O, pipe resizing,
//! module pipe duplication, and test readiness witnesses.

std::cfg_select! {
    unix => {
        mod unix;
        pub(super) use self::unix::{
            duplicate_module_pipe_writer, enlarge_child_output_pipe, fd_poll_ready_for_read,
            fd_poll_ready_for_write, raw_fd_read_target_len, read_child_stdout_output,
            read_raw_fd_uninit, read_serial_output, register_child_stdin_writable_with_poller,
            register_child_stdout_with_poller, unix_datagram_read_target_len,
            write_exec_failure_diagnostic_to_tty,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use self::unix::wait_child_stdout_ready_for_test;
    }
    windows => {
        mod windows;
        pub(super) use self::windows::{
            duplicate_module_pipe_writer, enlarge_child_output_pipe, read_child_stdout_output,
            read_serial_output, register_child_stdin_writable_with_poller,
            register_child_stdout_with_poller,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use self::windows::wait_child_stdout_ready_for_test;
    }
    _ => {
        mod unsupported;
        pub(super) use self::unsupported::{
            duplicate_module_pipe_writer, enlarge_child_output_pipe, read_child_stdout_output,
            read_serial_output, register_child_stdin_writable_with_poller,
            register_child_stdout_with_poller,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use self::unsupported::wait_child_stdout_ready_for_test;
    }
}
