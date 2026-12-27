//! WPEPlatform process and display initialization.
//!
//! Uses the modern WPE Platform API (wpe-platform-2.0) loaded dynamically at
//! runtime for GPU-accelerated web rendering instead of legacy wpebackend-fdo.

use std::marker::PhantomData;
use std::ptr::NonNull;

use super::display::WpePlatformDisplay;
use super::error::{DisplayError, DisplayResult};
use super::sys::{self, GMainContext, WpeApi};

/// Thread-affine owner of an acquired, pushed GLib `GMainContext`.
///
/// `!Send` and `!Sync` by construction so a `&ThreadMainContext` reference
/// serves as a compile-time witness that the calling thread owns its active
/// thread-default GLib context.
///
/// In production the Linux WPE reactor creates one `ThreadMainContext` for the
/// lifetime of the process on its dedicated `"neomacs-wpe-reactor"` thread and
/// never drops it: WebKit's `RunLoop::initializeMain()` binds the process-wide
/// `s_mainRunLoop` pointer to that thread's `ThreadSpecific<RunLoop::Holder>`,
/// and exiting that thread triggers `RunLoop::threadWillExit()` (which destroys
/// queued closures while holding `m_nextIterationLock`, deadlocking with
/// `ReceiveQueue` threads — issue #1507).
pub(super) struct ThreadMainContext {
    raw: NonNull<GMainContext>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl ThreadMainContext {
    /// Create, acquire, and push a new thread-default `GMainContext`.
    ///
    /// # Safety
    /// `api` must point to a live loaded WPE/GLib symbol table.
    pub(super) unsafe fn new(api: &'static WpeApi) -> DisplayResult<Self> {
        let context = (api.g_main_context_new)();
        let Some(raw) = NonNull::new(context) else {
            return Err(DisplayError::WebKit(
                "failed to create the WebKit GLib main context".into(),
            ));
        };
        if (api.g_main_context_acquire)(raw.as_ptr()) == 0 {
            (api.g_main_context_unref)(raw.as_ptr());
            return Err(DisplayError::WebKit(
                "failed to acquire the WebKit GLib main context".into(),
            ));
        }
        (api.g_main_context_push_thread_default)(raw.as_ptr());
        Ok(Self {
            raw,
            _not_send_sync: PhantomData,
        })
    }

    pub(super) const fn as_ptr(&self) -> *mut GMainContext {
        self.raw.as_ptr()
    }

    /// Block until at least one GLib/WebKit source or cross-thread
    /// `g_main_context_wakeup` is ready, then dispatch it.
    pub(super) fn iterate_blocking(&self) {
        // SAFETY: `self` is `!Send`/`!Sync` and owns the acquired context on
        // this thread.
        unsafe { (sys::loaded_api().g_main_context_iteration)(self.raw.as_ptr(), 1) };
    }

    /// Non-blocking drain of immediately ready GLib/WebKit sources (such as
    /// `WebPageProxy::close()`'s next-tick `ProcessToClose` closure), bounded
    /// by `max_iterations` so a repeating source cannot spin forever.
    pub(super) fn drain_pending(&self, max_iterations: usize) -> usize {
        let api = sys::loaded_api();
        let mut dispatched = 0;
        while dispatched < max_iterations {
            // SAFETY: `self` is `!Send`/`!Sync` and owns the acquired context
            // on this thread; `may_block = 0` never waits for external I/O.
            if unsafe { (api.g_main_context_iteration)(self.raw.as_ptr(), 0) } == 0 {
                break;
            }
            dispatched += 1;
        }
        dispatched
    }
}

impl Drop for ThreadMainContext {
    fn drop(&mut self) {
        unsafe {
            let api = sys::loaded_api();
            (api.g_main_context_pop_thread_default)(self.raw.as_ptr());
            (api.g_main_context_release)(self.raw.as_ptr());
            (api.g_main_context_unref)(self.raw.as_ptr());
        }
    }
}

/// Check if required sandbox tools are available
fn check_sandbox_prerequisites() -> Result<(), String> {
    // Check for bubblewrap
    let bwrap_available = std::process::Command::new("bwrap")
        .arg("--version")
        .output()
        .is_ok();

    // Check for xdg-dbus-proxy
    let dbus_proxy_available = std::process::Command::new("xdg-dbus-proxy")
        .arg("--version")
        .output()
        .is_ok();

    if !bwrap_available || !dbus_proxy_available {
        let mut missing = Vec::new();
        if !bwrap_available {
            missing.push("bubblewrap (bwrap)");
        }
        if !dbus_proxy_available {
            missing.push("xdg-dbus-proxy");
        }

        // Check if sandbox is disabled
        if std::env::var("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").is_ok() {
            tracing::warn!("WebKit sandbox disabled - missing: {}", missing.join(", "));
            return Ok(());
        }

        return Err(format!(
            "WebKit requires sandbox tools: {}. \
             Install them or set WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1 to disable sandbox (not recommended).",
            missing.join(", ")
        ));
    }

    Ok(())
}

/// Ownership of the thread-default GLib context backing a [`WpeBackend`].
enum BackendContextOwnership {
    /// Production reactor session: the process-lifetime [`ThreadMainContext`]
    /// is owned by the reactor thread and outlives every session display.
    ReactorOwned,
    /// Standalone unit test on the test thread: owns a local context dropped
    /// after `display`.
    #[cfg(test)]
    TestOwned { _context: ThreadMainContext },
}

/// WPE Backend manager using WPE Platform API.
///
/// Uses headless WPE Platform display for embedding web content
/// without requiring a Wayland compositor.
pub struct WpeBackend {
    /// Session-local display. Declared before `_context_ownership` so Rust
    /// drops every WPE/GObject reference while its owning thread-default
    /// context is alive.
    display: WpePlatformDisplay,
    _context_ownership: BackendContextOwnership,
}

impl WpeBackend {
    /// Initialize a standalone test WPE backend with its own local GLib
    /// context.
    ///
    /// # Safety
    /// `egl_display_hint` must be null or a valid EGL display pointer.
    #[cfg(test)]
    pub unsafe fn new(_egl_display_hint: *mut libc::c_void) -> DisplayResult<Self> {
        let api = sys::api().map_err(|err| DisplayError::WebKit(err.to_string()))?;
        let main_context = ThreadMainContext::new(api)?;
        let display = Self::create_display(None)?;
        Ok(Self {
            display,
            _context_ownership: BackendContextOwnership::TestOwned {
                _context: main_context,
            },
        })
    }

    /// Initialize a session-scoped WPE display on a thread that already owns
    /// an active [`ThreadMainContext`].
    ///
    /// # Safety
    /// WPE Platform initialization is confined to the reactor thread owning
    /// `context`.
    pub(super) unsafe fn new_on_context(
        _context: &ThreadMainContext,
        device_path: Option<&str>,
    ) -> DisplayResult<Self> {
        let display = Self::create_display(device_path)?;
        Ok(Self {
            display,
            _context_ownership: BackendContextOwnership::ReactorOwned,
        })
    }

    fn create_display(device_path: Option<&str>) -> DisplayResult<WpePlatformDisplay> {
        check_sandbox_prerequisites().map_err(DisplayError::WebKit)?;
        let platform_display = if let Some(path) = device_path {
            tracing::info!("WpeBackend: initializing WPE Platform for {path}");
            WpePlatformDisplay::new_headless_for_device(path)?
        } else {
            tracing::info!("WpeBackend: initializing WPE Platform on the default device");
            WpePlatformDisplay::new_headless()?
        };
        tracing::info!(
            egl_available = platform_display.has_egl(),
            "WpeBackend: reactor-local WPE display initialized"
        );
        Ok(platform_display)
    }

    /// Get the WPE Platform display
    pub fn platform_display(&self) -> &WpePlatformDisplay {
        &self.display
    }
}

impl Drop for WpeBackend {
    fn drop(&mut self) {
        tracing::debug!("WpeBackend dropped");
    }
}
