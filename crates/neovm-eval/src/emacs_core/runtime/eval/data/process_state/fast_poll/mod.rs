//! Platform zero-timeout fast-poll path (`epoll_wait(..., 0)` stack buffer on
//! Linux; falls through to `polling::Poller::wait` elsewhere).

std::cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub(super) use self::linux::try_poll_zero_timeout;
    }
    _ => {
        mod unsupported;
        pub(super) use self::unsupported::try_poll_zero_timeout;
    }
}
