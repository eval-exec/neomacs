//! Platform abstraction for pollable child-status wakeup sources (`pidfd` on
//! Linux; uninhabited elsewhere).

std::cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub use self::linux::Source;
    }
    _ => {
        mod unsupported;
        pub use self::unsupported::Source;
    }
}

pub struct ChildStatusSource(pub Source);
