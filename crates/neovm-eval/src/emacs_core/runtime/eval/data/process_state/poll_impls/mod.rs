//! Platform implementations of [`super::PollableResource`] and OS descriptor
//! traits (`AsRawFd`/`AsFd` on Unix, `AsRawHandle` on Windows).

std::cfg_select! {
    unix => {
        mod unix;
        pub(super) use self::unix::{MasterPtyTokenInner, withhold_key_of_tcp};
    }
    _ => {
        mod non_unix;
        pub(super) use self::non_unix::{MasterPtyTokenInner, withhold_key_of_tcp};
    }
}

std::cfg_select! {
    windows => {
        impl std::os::windows::io::AsRawHandle for super::ChildOutputReader {
            fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
                match self {
                    Self::Stdout(stdout) => stdout.as_raw_handle(),
                    Self::Shared(pipe) => pipe.as_raw_handle(),
                }
            }
        }
    }
    _ => {}
}
