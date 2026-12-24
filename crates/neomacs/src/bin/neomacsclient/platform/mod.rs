use std::cfg_select;

cfg_select! {
    unix => {
        mod unix;
        pub(super) use unix::*;
    }
    windows => {
        mod windows;
        pub(super) use windows::*;
    }
    _ => {
        mod unsupported;
        pub(super) use unsupported::*;
    }
}
