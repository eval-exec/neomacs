//! Runtime FFI layer for Linux WPEPlatform and WPE WebKit.

pub(crate) mod abi;
mod loader;

pub(crate) use abi::*;
pub(crate) use loader::{FormatOps, WpeApi, WpeBufferFormatsApi, WpePlatformAbi, api, loaded_api};

#[cfg(test)]
pub(crate) use loader::{DISABLE_WPE_ENV, WPE_LIB_DIR_ENV, WpeLoadError, load_from_dir};

/// Helper for live-WPE tests: returns the loaded [`WpeApi`] when WPE WebKit is
/// installed, fails loudly if `NEOMACS_REQUIRE_WPE_TESTS=1` is set and WPE is
/// missing, or returns `None` so callers can skip cleanly on WPE-less hosts.
#[cfg(test)]
pub(crate) fn require_wpe_for_test() -> Option<&'static WpeApi> {
    match api() {
        Ok(api) => Some(api),
        Err(err) => {
            if std::env::var_os("NEOMACS_REQUIRE_WPE_TESTS")
                .is_some_and(|v| !v.is_empty() && v != std::ffi::OsStr::new("0"))
            {
                panic!("NEOMACS_REQUIRE_WPE_TESTS=1 is set, but WPE WebKit failed to load: {err}");
            }
            eprintln!("skipping live WPE test: {err}");
            None
        }
    }
}

#[cfg(test)]
#[path = "tests/sys_test.rs"]
mod tests;
