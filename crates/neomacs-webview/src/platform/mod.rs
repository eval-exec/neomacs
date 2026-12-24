use std::cfg_select;

cfg_select! {
    all(feature = "webview", target_os = "linux") => {
        mod linux;
        pub(crate) use linux::LinuxPlatform as CurrentPlatform;

        /// Configure platform WebView environment variables before spawning any threads.
        ///
        /// # Safety
        /// The caller must ensure no other threads exist in the current process.
        pub(crate) unsafe fn configure_before_threads() {
            // SAFETY: caller guarantees this process is single-threaded.
            unsafe { linux::configure_before_threads() };
        }
    }
    all(feature = "webview", target_os = "macos") => {
        mod macos;
        pub(crate) use macos::MacPlatform as CurrentPlatform;

        /// Configure platform WebView environment variables before spawning any threads.
        ///
        /// # Safety
        /// The caller must ensure no other threads exist in the current process.
        pub(crate) unsafe fn configure_before_threads() {}
    }
    all(feature = "webview", target_os = "windows") => {
        mod windows;
        pub(crate) use windows::WindowsPlatform as CurrentPlatform;

        /// Configure platform WebView environment variables before spawning any threads.
        ///
        /// # Safety
        /// The caller must ensure no other threads exist in the current process.
        pub(crate) unsafe fn configure_before_threads() {}
    }
    _ => {
        mod unsupported;
        pub(crate) use unsupported::UnsupportedPlatform as CurrentPlatform;

        /// Configure platform WebView environment variables before spawning any threads.
        ///
        /// # Safety
        /// The caller must ensure no other threads exist in the current process.
        pub(crate) unsafe fn configure_before_threads() {}
    }
}
