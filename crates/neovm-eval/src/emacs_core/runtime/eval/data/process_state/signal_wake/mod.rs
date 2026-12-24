//! Platform inner struct for the POSIX signal self-pipe registered on
//! [`super::ProcessWaitBackend`].
//!
//! Layout contract:
//! - On Unix: wraps `Option<RawFd>` (8 bytes, exact same layout as a bare
//!   `Option<RawFd>` field on `ProcessWaitBackend`).
//! - On non-Unix: zero-sized unit struct (0 bytes, exact same layout as an
//!   absent field on `ProcessWaitBackend`).

pub(crate) const SIGNAL_KEY: usize = usize::MAX - 1;

std::cfg_select! {
    unix => {
        mod unix;
        pub(crate) use self::unix::PlatformSignalWake;
    }
    _ => {
        mod unsupported;
        pub(crate) use self::unsupported::PlatformSignalWake;
    }
}
