//! Drop a privilege guard, then read the error.
//!
//! GNU Emacs reads `GetLastError` after `restore_privilege` and
//! `revert_to_self` for the `CreateSymbolicLink` retry (`src/w32.c:1240-1242`,
//! then `6188-6189`) and for the `SeDebugPrivilege` `OpenProcess` retry
//! (`src/w32.c:7506-7516`). `readlink` (`src/w32.c:6437`, restore at
//! `6454-6457`) and `acl_set_file` (`src/w32.c:6813`, restore at `6868-6873`)
//! read the error while the privilege is still enabled, so this order is not
//! a property of the guard's `Drop`.

/// Drop `guard`, then read the error only when `created` is false.
///
/// The read callback runs after `guard` has dropped. The Windows symlink retry
/// passes `|| GetLastError()` here. `created` is only a `bool`, so an
/// in-window last-error value cannot replace the code this function returns.
/// Thread last-error slot for token setup in `w32_security`.
///
/// The symlink retry does not use this. Its one raw `GetLastError` stays in
/// the closure passed to [`observe_after_privilege_drop`].
#[cfg(windows)]
pub(super) fn thread_last_error() -> u32 {
    use windows_sys::Win32::Foundation::GetLastError;
    // SAFETY: reads the calling thread's last-error slot.
    unsafe { GetLastError() }
}

pub fn observe_after_privilege_drop<G>(
    guard: G,
    created: bool,
    read_last_error: impl FnOnce() -> u32,
) -> Result<(), u32> {
    drop(guard);
    if created {
        Ok(())
    } else {
        Err(read_last_error())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct DropFlag<'a>(&'a Cell<bool>);

    impl Drop for DropFlag<'_> {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    #[test]
    fn last_error_is_read_only_after_the_privilege_guard_drops() {
        let dropped = Cell::new(false);
        let guard = DropFlag(&dropped);
        let mut read_after_drop = false;
        let result = observe_after_privilege_drop(guard, false, || {
            read_after_drop = dropped.get();
            0xC3
        });
        assert!(dropped.get());
        assert!(
            read_after_drop,
            "last-error read ran before the privilege guard dropped"
        );
        assert_eq!(result, Err(0xC3));
    }

    #[test]
    fn created_operation_does_not_read_last_error() {
        let dropped = Cell::new(false);
        let guard = DropFlag(&dropped);
        let result = observe_after_privilege_drop(guard, true, || {
            panic!("last-error read must not run when the operation succeeded");
        });
        assert!(dropped.get());
        assert_eq!(result, Ok(()));
    }
}
