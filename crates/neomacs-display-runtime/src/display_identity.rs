//! Resolve terminal/frame identity from the backend winit actually selected.

use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::event_loop::EventLoop;

#[derive(Debug)]
pub enum DisplayIdentityError {
    Unavailable(raw_window_handle::HandleError),
    UnsupportedBackend,
}

/// Capture connection provenance before winit opens the display: Wayland can
/// consume/remove WAYLAND_SOCKET while connecting. These are naming hints, not
/// a backend selection policy; only the opened display handle selects backend.
pub struct DisplayIdentityResolver {
    wayland: WaylandConnectionName,
    x11: Option<String>,
}

enum WaylandConnectionName {
    InheritedSocket,
    Environment(Option<String>),
}

/// Linux graphical display server backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxDisplayBackend {
    Wayland,
    X11,
}

/// Explicit `-d` / `--display` / `-display` target classified by display syntax.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplicitDisplayRequest {
    pub backend: LinuxDisplayBackend,
    pub display: String,
}

/// Snapshot of display-selection environment variables with empty values normalized
/// to `None` (matching winit's UTF-8, non-empty environment checks).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinuxDisplayEnv {
    pub wayland_display: Option<String>,
    pub wayland_socket: Option<String>,
    pub x11_display: Option<String>,
}

impl LinuxDisplayEnv {
    pub fn capture() -> Self {
        let nonempty = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            wayland_display: nonempty("WAYLAND_DISPLAY"),
            wayland_socket: nonempty("WAYLAND_SOCKET"),
            x11_display: nonempty("DISPLAY"),
        }
    }

    pub fn has_wayland(&self) -> bool {
        self.wayland_display.is_some() || self.wayland_socket.is_some()
    }

    pub fn has_x11(&self) -> bool {
        self.x11_display.is_some()
    }
}

/// Startup backend selection plan derived purely from CLI `-d` and environment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinuxEventLoopPlan {
    /// Explicit `-d`/`--display` target: force this backend with no cross-backend fallback.
    Forced(ExplicitDisplayRequest),
    /// Both Wayland and X11 are configured in the environment: try Wayland
    /// first, falling back to X11 ONLY if Wayland connection/startup fails.
    WaylandThenX11,
    /// Only Wayland is configured in the environment.
    WaylandOnly,
    /// Only X11 is configured in the environment.
    X11Only,
    /// Neither Wayland nor X11 display is configured.
    NoneConfigured,
}

/// Resolved Linux backend to pass to `EventLoop::builder()`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedLinuxBackend {
    pub backend: LinuxDisplayBackend,
    /// Present when auto mode attempted Wayland first, the Wayland connection
    /// probe failed, and startup fell back to X11.
    pub fallback_from_wayland: Option<String>,
}

/// Returns true iff `display` matches standard X11 display syntax
/// `[protocol/][hostname]:display_number[.screen_number]` (e.g. `:0`, `:0.0`,
/// `localhost:10.0`, `unix:0`, `[::1]:0`, `/tmp/launch-xxx/org.xquartz:0`).
pub fn is_x11_display_name(display: &str) -> bool {
    if display.is_empty() || display.contains('\0') {
        return false;
    }
    let Some((_, display_and_screen)) = display.rsplit_once(':') else {
        return false;
    };
    if display_and_screen.is_empty() {
        return false;
    }
    match display_and_screen.split_once('.') {
        Some((dpy, screen)) => {
            !dpy.is_empty()
                && dpy.bytes().all(|b| b.is_ascii_digit())
                && !screen.is_empty()
                && screen.bytes().all(|b| b.is_ascii_digit())
        }
        None => display_and_screen.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// Classify an explicit `-d` / `--display` / `-display` argument.
///
/// X11 display syntax selects X11; any other non-empty, NUL-free name
/// (such as `wayland-0`, a custom compositor socket name, or an absolute
/// Wayland socket path) selects Wayland.
pub fn classify_explicit_display(display: &str) -> Option<ExplicitDisplayRequest> {
    if display.is_empty() || display.contains('\0') {
        return None;
    }
    let backend = if is_x11_display_name(display) {
        LinuxDisplayBackend::X11
    } else {
        LinuxDisplayBackend::Wayland
    };
    Some(ExplicitDisplayRequest {
        backend,
        display: display.to_owned(),
    })
}

/// Build the Linux event-loop backend plan from an optional explicit CLI
/// display and the process display environment.
pub fn plan_linux_event_loop(
    explicit: Option<&ExplicitDisplayRequest>,
    env: &LinuxDisplayEnv,
) -> LinuxEventLoopPlan {
    if let Some(req) = explicit {
        return LinuxEventLoopPlan::Forced(req.clone());
    }
    match (env.has_wayland(), env.has_x11()) {
        (true, true) => LinuxEventLoopPlan::WaylandThenX11,
        (true, false) => LinuxEventLoopPlan::WaylandOnly,
        (false, true) => LinuxEventLoopPlan::X11Only,
        (false, false) => LinuxEventLoopPlan::NoneConfigured,
    }
}

/// Resolve the concrete backend to open from `plan` using caller-supplied
/// connection probes.
///
/// `winit::EventLoopBuilder::build` permanently marks its process-global
/// `EVENT_LOOP_CREATED` flag before backend initialization, so Wayland-to-X11
/// fallback in auto mode MUST probe Wayland reachability before calling
/// `EventLoopBuilder::build`.
pub fn resolve_linux_event_loop_backend<FW, FX>(
    plan: &LinuxEventLoopPlan,
    env: &LinuxDisplayEnv,
    probe_wayland: FW,
    probe_x11: FX,
) -> Result<ResolvedLinuxBackend, String>
where
    FW: FnOnce() -> Result<(), String>,
    FX: FnOnce(&str) -> Result<(), String>,
{
    match plan {
        LinuxEventLoopPlan::Forced(ExplicitDisplayRequest {
            backend: LinuxDisplayBackend::Wayland,
            ..
        })
        | LinuxEventLoopPlan::WaylandOnly => Ok(ResolvedLinuxBackend {
            backend: LinuxDisplayBackend::Wayland,
            fallback_from_wayland: None,
        }),
        LinuxEventLoopPlan::Forced(ExplicitDisplayRequest {
            backend: LinuxDisplayBackend::X11,
            display,
        }) => {
            probe_x11(display)?;
            Ok(ResolvedLinuxBackend {
                backend: LinuxDisplayBackend::X11,
                fallback_from_wayland: None,
            })
        }
        LinuxEventLoopPlan::WaylandThenX11 => match probe_wayland() {
            Ok(()) => Ok(ResolvedLinuxBackend {
                backend: LinuxDisplayBackend::Wayland,
                fallback_from_wayland: None,
            }),
            Err(wayland_err) => {
                let x11_display = env.x11_display.as_deref().unwrap_or("");
                probe_x11(x11_display).map_err(|x11_err| {
                    format!(
                        "Wayland connection failed ({wayland_err}); X11 fallback failed ({x11_err})"
                    )
                })?;
                Ok(ResolvedLinuxBackend {
                    backend: LinuxDisplayBackend::X11,
                    fallback_from_wayland: Some(wayland_err),
                })
            }
        },
        LinuxEventLoopPlan::X11Only => {
            let x11_display = env.x11_display.as_deref().unwrap_or("");
            probe_x11(x11_display)?;
            Ok(ResolvedLinuxBackend {
                backend: LinuxDisplayBackend::X11,
                fallback_from_wayland: None,
            })
        }
        LinuxEventLoopPlan::NoneConfigured => Err(
            "No graphical display configured (neither WAYLAND_DISPLAY, WAYLAND_SOCKET, nor DISPLAY is set); pass --display DISPLAY or use -nw for terminal mode"
                .to_owned(),
        ),
    }
}

/// Validate that a `WAYLAND_SOCKET` environment value parses as an open Unix
/// socket file descriptor without taking ownership of the descriptor.
#[cfg(target_os = "linux")]
pub(crate) fn is_valid_wayland_socket_fd(socket: &str) -> bool {
    socket.parse::<i32>().ok().is_some_and(|fd| {
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat writes into suitably aligned storage without
        // taking ownership of fd. Read the result only on success.
        unsafe {
            libc::fstat(fd, metadata.as_mut_ptr()) == 0
                && metadata.assume_init().st_mode & libc::S_IFMT == libc::S_IFSOCK
        }
    })
}

/// Mark a valid inherited `WAYLAND_SOCKET` descriptor `FD_CLOEXEC` so child
/// processes never inherit it after we drop the `WAYLAND_SOCKET` env var.
#[cfg(target_os = "linux")]
pub(crate) fn mark_wayland_socket_cloexec(socket: &str) -> bool {
    if !is_valid_wayland_socket_fd(socket) {
        return false;
    }
    let Ok(fd) = socket.parse::<i32>() else {
        return false;
    };
    // SAFETY: `fd` was verified to be an open socket descriptor by `fstat`, and
    // `F_GETFD`/`F_SETFD` only update the descriptor's own close-on-exec flag.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        flags != -1 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) != -1
    }
}

/// Apply an explicit CLI `-d` / `--display` target to the process environment
/// before any worker threads are spawned, so winit (`XOpenDisplay(NULL)` /
/// `Connection::connect_to_env`), `DisplayIdentityResolver`, and X11 scale/hint
/// helpers all observe the requested display.
///
/// # Safety
/// Must be called while the process is still single-threaded (matching
/// `std::env::set_var` / `std::env::remove_var` requirements in Rust 2024).
#[cfg(target_os = "linux")]
pub unsafe fn apply_explicit_display_before_threads(
    explicit_display: Option<&str>,
) -> Option<ExplicitDisplayRequest> {
    let request = explicit_display.and_then(classify_explicit_display)?;
    match request.backend {
        LinuxDisplayBackend::X11 => {
            // Mirror GNU `x-handle-display` (lisp/term/common-win.el:157):
            // update `DISPLAY` so winit's `XOpenDisplay(NULL)`, X11 helpers,
            // and child processes see the requested X display. Leave
            // `WAYLAND_DISPLAY` intact because winit is forced to X11 via
            // `EventLoopBuilderExtX11::with_x11`.
            unsafe {
                std::env::set_var("DISPLAY", &request.display);
            }
        }
        LinuxDisplayBackend::Wayland => {
            // Clear `WAYLAND_SOCKET` so an inherited socket descriptor cannot
            // shadow the explicitly named Wayland display, and mark any valid
            // socket fd `FD_CLOEXEC` so child processes do not inherit it.
            if let Ok(socket) = std::env::var("WAYLAND_SOCKET") {
                let _ = mark_wayland_socket_cloexec(&socket);
            }
            unsafe {
                std::env::set_var("WAYLAND_DISPLAY", &request.display);
                std::env::remove_var("WAYLAND_SOCKET");
            }
        }
    }
    Some(request)
}

/// How an interactive daemon hosts native graphical frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonGuiHostingPlan {
    /// Retain a native graphical host on the OS main thread at startup.
    ///
    /// Used on Windows when a startup display is configured, and on Linux when
    /// an inherited `WAYLAND_SOCKET` descriptor is valid and must be consumed
    /// on startup.
    OpenAtStartup,
    /// Start unhosted and open a graphical connection lazily when the first
    /// graphical frame is requested.
    ///
    /// Used on Linux daemons without an inherited `WAYLAND_SOCKET` so the
    /// process's single winit event loop is not committed before a frame asks
    /// for a display, and on every macOS daemon: the window server needs no
    /// environment to be reachable, and GNU's Nextstep port first contacts it
    /// from `window-system-initialization` (`lisp/term/ns-win.el:807`).
    OpenOnFirstGraphicalFrame,
    /// Do not host native graphical frames for this daemon.
    ///
    /// Used on Windows without a startup display, or on Linux when an inherited
    /// `WAYLAND_SOCKET` is not a valid open socket descriptor (refused for the
    /// life of the daemon without consuming it).
    HeadlessOnly,
}

/// Pure planning function for Linux interactive daemon graphical hosting.
///
/// An inherited `WAYLAND_SOCKET` is decided once at startup: a valid descriptor
/// opens a host at startup, and an invalid one is refused for the life of the
/// daemon. Without `WAYLAND_SOCKET`, a Linux daemon defers opening any display
/// until a frame asks for one.
pub fn plan_linux_daemon_gui_hosting(
    env: &LinuxDisplayEnv,
    wayland_socket_valid: bool,
) -> DaemonGuiHostingPlan {
    if env.wayland_socket.is_some() {
        if wayland_socket_valid {
            DaemonGuiHostingPlan::OpenAtStartup
        } else {
            DaemonGuiHostingPlan::HeadlessOnly
        }
    } else {
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    }
}

/// Decide how an interactive daemon should host native graphical frames based
/// on the current process environment.
///
/// On Linux, an inherited `WAYLAND_SOCKET` descriptor is borrowed via `fstat`
/// before winit can consume it; refusal leaves it and its environment entry
/// available to the daemon and its children.
pub fn plan_daemon_gui_hosting() -> DaemonGuiHostingPlan {
    #[cfg(target_os = "macos")]
    {
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        if ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        {
            DaemonGuiHostingPlan::OpenAtStartup
        } else {
            DaemonGuiHostingPlan::HeadlessOnly
        }
    }
    #[cfg(target_os = "linux")]
    {
        let environment = LinuxDisplayEnv::capture();
        let wayland_socket_valid = environment.wayland_socket.as_deref().is_some_and(|socket| {
            let valid = is_valid_wayland_socket_fd(socket);
            if !valid {
                tracing::warn!(
                    "daemon continuing without graphical hosting: invalid WAYLAND_SOCKET; expected an open socket descriptor"
                );
            }
            valid
        });
        plan_linux_daemon_gui_hosting(&environment, wayland_socket_valid)
    }
}

/// Whether the Unix socket a `WAYLAND_DISPLAY` value names is actively
/// accepting connections: an absolute path as given, otherwise the name under
/// `runtime_dir` (`XDG_RUNTIME_DIR`), matching libwayland's resolution rules.
///
/// Uses a non-blocking `AF_UNIX` `connect` (`SOCK_NONBLOCK | SOCK_CLOEXEC`) so
/// a stale socket file left by an exited compositor returns `false`
/// (`ECONNREFUSED`) while a paused/busy compositor with a full listen backlog
/// returns `true` (`EAGAIN` / `EINPROGRESS`) immediately without blocking.
#[cfg(target_os = "linux")]
pub(crate) fn wayland_display_socket_reachable(
    display: &str,
    runtime_dir: Option<&std::ffi::OsStr>,
) -> bool {
    use rustix::io::Errno;
    use rustix::net::{
        AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with,
    };

    let socket = if display.starts_with('/') {
        Some(std::path::PathBuf::from(display))
    } else {
        runtime_dir.map(|runtime| std::path::Path::new(runtime).join(display))
    };
    let Some(socket) = socket else {
        return false;
    };
    let Ok(addr) = SocketAddrUnix::new(&socket) else {
        return false;
    };
    let Ok(fd) = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    ) else {
        return false;
    };
    match connect(&fd, &addr) {
        Ok(()) | Err(Errno::AGAIN | Errno::INPROGRESS) => true,
        Err(_) => false,
    }
}

/// Decision for a daemon attempting to establish a late graphical connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LateDaemonDisplayPlan {
    /// A reachable display matches the request; proceed to open winit.
    Ready(Option<ExplicitDisplayRequest>),
    /// No display is reachable from the process environment yet; keep the
    /// ordinary refusal without consuming winit's one-shot event loop.
    NoDisplayAvailable,
    /// Caller explicitly named a display that does not match any reachable
    /// display in the process environment; refuse without consuming winit.
    MismatchedDisplay(String),
}

/// Pure planning function for late daemon graphical admission.
///
/// Because winit reads `WAYLAND_DISPLAY`/`DISPLAY` from the process environment
/// and `std::env::set_var` is unsound after threads exist, a late daemon host
/// can only open a display present in the process environment. Validating an
/// explicit `requested` display name *before* building the winit event loop
/// keeps first-call and post-install admission consistent and preserves the
/// process's single event loop on bogus display names.
pub fn plan_late_daemon_display(
    requested: Option<&str>,
    env: &LinuxDisplayEnv,
    wayland_reachable: bool,
) -> LateDaemonDisplayPlan {
    if env.wayland_socket.is_some() {
        return LateDaemonDisplayPlan::NoDisplayAvailable;
    }
    let has_wayland = env.wayland_display.is_some() && wayland_reachable;
    let has_x11 = env.x11_display.is_some();
    match requested {
        None => {
            if has_wayland || has_x11 {
                LateDaemonDisplayPlan::Ready(None)
            } else {
                LateDaemonDisplayPlan::NoDisplayAvailable
            }
        }
        Some(name) => {
            if !name.is_empty() && has_wayland && env.wayland_display.as_deref() == Some(name) {
                LateDaemonDisplayPlan::Ready(Some(ExplicitDisplayRequest {
                    backend: LinuxDisplayBackend::Wayland,
                    display: name.to_owned(),
                }))
            } else if !name.is_empty() && has_x11 && env.x11_display.as_deref() == Some(name) {
                LateDaemonDisplayPlan::Ready(Some(ExplicitDisplayRequest {
                    backend: LinuxDisplayBackend::X11,
                    display: name.to_owned(),
                }))
            } else if has_wayland || has_x11 {
                LateDaemonDisplayPlan::MismatchedDisplay(format!(
                    "Cannot connect to display \"{name}\": late daemon GUI hosting only supports the daemon's environment display"
                ))
            } else {
                LateDaemonDisplayPlan::NoDisplayAvailable
            }
        }
    }
}

/// Evaluate [`plan_late_daemon_display`] against the current process
/// environment.
pub fn plan_late_daemon_display_from_env(requested: Option<&str>) -> LateDaemonDisplayPlan {
    #[cfg(target_os = "macos")]
    {
        // One window server serves the login session, and GNU's Nextstep port
        // accepts any name for it (`src/nsterm.m:5940`, `ns_term_init`).
        let _ = requested;
        LateDaemonDisplayPlan::Ready(None)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = requested;
        LateDaemonDisplayPlan::NoDisplayAvailable
    }
    #[cfg(target_os = "linux")]
    {
        let env = LinuxDisplayEnv::capture();
        if env.wayland_socket.is_some() {
            return LateDaemonDisplayPlan::NoDisplayAvailable;
        }
        // An explicit request matching DISPLAY does not need to probe Wayland
        // at all, so a broken or slow Wayland socket cannot interfere with it.
        if let Some(name) = requested
            && !name.is_empty()
            && env.x11_display.as_deref() == Some(name)
        {
            return LateDaemonDisplayPlan::Ready(Some(ExplicitDisplayRequest {
                backend: LinuxDisplayBackend::X11,
                display: name.to_owned(),
            }));
        }
        let wayland_reachable = env.wayland_display.as_deref().is_some_and(|display| {
            wayland_display_socket_reachable(
                display,
                std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
            )
        });
        plan_late_daemon_display(requested, &env, wayland_reachable)
    }
}

impl DisplayIdentityResolver {
    pub fn capture_environment() -> Self {
        let environment = LinuxDisplayEnv::capture();
        Self {
            wayland: if environment.wayland_socket.is_some() {
                WaylandConnectionName::InheritedSocket
            } else {
                WaylandConnectionName::Environment(environment.wayland_display)
            },
            x11: environment.x11_display,
        }
    }

    pub(crate) fn resolve(
        self,
        event_loop: &EventLoop,
        system_name: &str,
    ) -> Result<GraphicalDisplayIdentity, DisplayIdentityError> {
        let display = event_loop
            .display_handle()
            .map_err(DisplayIdentityError::Unavailable)?;
        let backend = match display.as_raw() {
            RawDisplayHandle::Wayland(_) => GraphicalBackend::Wayland,
            RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_) => GraphicalBackend::X11,
            RawDisplayHandle::AppKit(_) => GraphicalBackend::Cocoa,
            RawDisplayHandle::Windows(_) => GraphicalBackend::Windows,
            RawDisplayHandle::Android(_) => GraphicalBackend::Android,
            RawDisplayHandle::Web(_) => GraphicalBackend::Web,
            _ => return Err(DisplayIdentityError::UnsupportedBackend),
        };
        let name = match backend {
            GraphicalBackend::Wayland => match self.wayland {
                WaylandConnectionName::InheritedSocket => None,
                WaylandConnectionName::Environment(name) => name,
            },
            GraphicalBackend::X11 => self.x11,
            GraphicalBackend::Cocoa => Some(system_name.to_owned()),
            GraphicalBackend::Windows | GraphicalBackend::Android | GraphicalBackend::Web => None,
        };
        Ok(name
            .and_then(|name| GraphicalDisplayIdentity::named(backend, name).ok())
            .unwrap_or_else(|| GraphicalDisplayIdentity::anonymous_connection(backend)))
    }
}

#[cfg(test)]
#[path = "display_identity/tests/display_identity_test.rs"]
mod tests;
