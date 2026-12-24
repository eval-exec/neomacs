//! Platform abstraction for serial port process descriptors (`Device` and
//! `SerialPort`).

std::cfg_select! {
    unix => {
        mod unix;
        pub use self::unix::Device;
    }
    windows => {
        mod windows;
        pub use self::windows::Device;
    }
    _ => {
        mod unsupported;
        pub use self::unsupported::Device;
    }
}

pub struct SerialPort(pub Device);

/// `CancelIoEx` returns before the kernel has finished writing the overlapped
/// block. `wait` is `GetOverlappedResult(..., TRUE)`. It runs while `posted`
/// is still set, and `posted` is cleared only after `wait` returns.
#[cfg(any(windows, test))]
fn finish_cancelled_serial_read(posted: &mut bool, wait: impl FnOnce(&bool)) {
    if !*posted {
        return;
    }
    wait(posted);
    *posted = false;
}

#[cfg(test)]
mod serial_cancel_order {
    use super::finish_cancelled_serial_read;

    #[test]
    fn cancel_waits_before_clearing_posted() {
        let mut posted = true;
        let mut waited_while_posted = false;
        finish_cancelled_serial_read(&mut posted, |still_posted| {
            waited_while_posted = *still_posted;
        });
        assert!(waited_while_posted);
        assert!(!posted);
    }

    #[test]
    fn idle_serial_read_does_not_wait() {
        let mut posted = false;
        let mut waited = false;
        finish_cancelled_serial_read(&mut posted, |_still_posted| {
            waited = true;
        });
        assert!(!waited);
        assert!(!posted);
    }
}
