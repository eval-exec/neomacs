//! Deterministic, isolated display sessions for GUI test suites.
//!
//! Extracted verbatim from neomacs-gui-tests' harness so every suite (GUI
//! today, perf and others next) mounts the same environment: an Xvfb over
//! loopback TCP with no `/tmp` lock, or a weston-headless compositor with a
//! private runtime directory, each owned by the caller's artifact root and
//! torn down deterministically.  See `DisplaySession` for the ownership
//! contract.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static NEXT_WESTON_SOCKET_SEQ: AtomicU64 = AtomicU64::new(0);

/// Arrange for a spawned compositor child to receive `SIGKILL` automatically if
/// its parent test process dies abruptly (e.g. nextest timeout or `SIGKILL`),
/// so no orphaned headless compositor outlives the test.
#[cfg(target_os = "linux")]
fn configure_parent_death_signal(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    const PR_SET_PDEATHSIG: std::ffi::c_int = 1;
    const SIGKILL: std::ffi::c_int = 9;

    unsafe extern "C" {
        fn prctl(
            option: std::ffi::c_int,
            arg2: std::ffi::c_ulong,
            arg3: std::ffi::c_ulong,
            arg4: std::ffi::c_ulong,
            arg5: std::ffi::c_ulong,
        ) -> std::ffi::c_int;
        fn getppid() -> i32;
        fn _exit(status: std::ffi::c_int) -> !;
    }

    let parent_pid = std::process::id() as i32;
    // SAFETY: `prctl(PR_SET_PDEATHSIG, SIGKILL)`, `getppid()`, and `_exit(1)`
    // are async-signal-safe syscalls valid between `fork` and `exec`. Checking
    // `getppid() != parent_pid` immediately after `prctl` closes the race where
    // the parent exits between `fork` and `prctl`.
    unsafe {
        command.pre_exec(move || {
            if prctl(PR_SET_PDEATHSIG, SIGKILL as std::ffi::c_ulong, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if getppid() != parent_pid {
                _exit(1);
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn configure_parent_death_signal(_command: &mut Command) {}

/// Output resolution and compositor scale are one test environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandOutput {
    Standard,
    HiDpi4k,
    HiDpi8k,
}

/// Normal tests avoid background rasterization. The patterned profile exists
/// to exercise genuine compositor startup latency in presentation regressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WestonDesktop {
    Solid,
    DefaultPattern,
    /// kiosk-shell: each toplevel is fullscreen on the output, so the first
    /// configure is the output size rather than the size the client requested.
    Kiosk,
}

#[derive(Debug)]
pub struct DisplaySession {
    child: Option<Child>,
    env: Vec<(String, String)>,
    cleanup_dir: Option<PathBuf>,
    runtime_directory: Option<RuntimeDirectory>,
    /// Keeps a `/proc/<pid>/fd/<n>` runtime address valid for the session's
    /// lifetime: the address resolves through this open descriptor, so the
    /// File must outlive every consumer of the env.  Sway sessions use this
    /// directly; weston sessions hold theirs inside [`RuntimeDirectory`].
    _held_directory: Option<fs::File>,
}

impl DisplaySession {
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// The compositor's process id, when this session owns one.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// The degenerate session: no owned process and no environment, for
    /// scenarios that run on the machine's current desktop (macOS, Windows)
    /// rather than a harness-owned display.
    pub fn current_desktop() -> Self {
        Self {
            child: None,
            env: Vec::new(),
            cleanup_dir: None,
            runtime_directory: None,
            _held_directory: None,
        }
    }

    /// The session of an editor that is its own compositor: no display, and
    /// Mesa's software Vulkan driver as the only one. `None` when no Vulkan
    /// loader variable names that driver.
    #[cfg(target_os = "linux")]
    pub fn software_rendering_only() -> Option<Self> {
        let named =
            ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES"].map(std::env::var_os);
        let driver = lavapipe_icd(named.iter().flatten().map(|files| files.as_os_str()))?
            .into_os_string()
            .into_string()
            .ok()?;
        let mut session = Self::current_desktop();
        session.env = only_vulkan_driver(driver);
        Some(session)
    }
}

impl Drop for DisplaySession {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(path) = self.cleanup_dir.take() {
            let _ = fs::remove_dir_all(path);
        }
        self.runtime_directory.take();
    }
}

/// An owned compositor runtime, independent of the user's desktop and TMPDIR.
#[derive(Debug)]
struct RuntimeDirectory {
    path: PathBuf,
    address: PathBuf,
    _directory: fs::File,
}

impl RuntimeDirectory {
    fn new(artifact_root: &Path) -> io::Result<Self> {
        fs::create_dir_all(artifact_root)?;
        let mut nonce = [0_u8; 8];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        let path = artifact_root.join(format!(
            "wayland-runtime-{:016x}",
            u64::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path)?;
        let opened = (|| {
            set_owner_only_dir_permissions(&path)?;
            let directory = fs::File::open(&path)?;
            cfg_select! {
                target_os = "linux" => {
                    use std::os::fd::AsRawFd;
                    // /proc follows the held directory, so long checkout paths
                    // cannot exceed sockaddr_un's limit. No global env mutation.
                    let address = PathBuf::from(format!("/proc/{}/fd/{}", std::process::id(), directory.as_raw_fd()));
                }
                _ => { let address = path.clone(); }
            }
            Ok(Self {
                path: path.clone(),
                address,
                _directory: directory,
            })
        })();
        if opened.is_err() {
            let _ = fs::remove_dir(&path);
        }
        opened
    }
}

impl Drop for RuntimeDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn start_weston_headless(
    artifact_root: &Path,
    output: WaylandOutput,
) -> io::Result<DisplaySession> {
    start_weston_with_desktop(artifact_root, output, WestonDesktop::Solid)
}

/// Pixman Weston plus Xwayland.
///
/// The CI Weston build has no GL renderer. An X11 GTK Emacs needs the
/// Xwayland display; a Wayland client uses the socket in the same session.
pub fn start_weston_pixman_xwayland(artifact_root: &Path) -> io::Result<DisplaySession> {
    let runtime_directory = RuntimeDirectory::new(artifact_root)?;
    let runtime_dir = runtime_directory.address.clone();
    fs::create_dir_all(artifact_root)?;
    let log_path = artifact_root.join("weston-pixman-xwayland.log");
    let seq = NEXT_WESTON_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    let socket = format!("neomacs-infra-weston-{}-{seq}", std::process::id());
    let mut command = Command::new("weston");
    command
        .arg("--config")
        .arg(crate::crate_root!().join("fixtures/weston-headless.ini"))
        .arg("--backend=headless")
        .arg("--renderer=pixman")
        .arg("--xwayland")
        .arg(format!("--socket={socket}"))
        .arg("--idle-time=0")
        .arg("--width=1280")
        .arg("--height=800")
        .arg("--scale=1")
        .arg(format!("--log={}", log_path.display()))
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_parent_death_signal(&mut command);
    let mut child = command.spawn()?;
    let socket_path = runtime_dir.join(&socket);
    match wait_for_path_for_child(&socket_path, &mut child, Duration::from_secs(5))? {
        WaitForPathOutcome::Ready => {}
        WaitForPathOutcome::ChildExited(status) => {
            return Err(io::Error::other(format!(
                "weston exited ({status}) before creating Wayland socket {}; log: {}",
                socket_path.display(),
                read_log_tail(&log_path)
            )));
        }
        WaitForPathOutcome::TimedOut => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "weston did not create Wayland socket {}; log: {}",
                    socket_path.display(),
                    read_log_tail(&log_path)
                ),
            ));
        }
    }
    let Some(display) = wait_for_xwayland_display(&log_path, Duration::from_secs(5)) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "weston did not report an Xwayland display; log: {}",
                read_log_tail(&log_path)
            ),
        ));
    };
    Ok(DisplaySession {
        child: Some(child),
        env: vec![
            ("XDG_RUNTIME_DIR".to_string(), path_to_string(&runtime_dir)),
            ("WAYLAND_DISPLAY".to_string(), socket),
            ("DISPLAY".to_string(), display),
            locale_pin(),
        ],
        cleanup_dir: None,
        runtime_directory: Some(runtime_directory),
        _held_directory: None,
    })
}

pub fn start_weston_with_desktop(
    artifact_root: &Path,
    output: WaylandOutput,
    desktop: WestonDesktop,
) -> io::Result<DisplaySession> {
    let (width, height, scale) = match output {
        WaylandOutput::Standard => (1280, 800, 1),
        // Weston takes logical dimensions: this produces a 3840x2160 output.
        WaylandOutput::HiDpi4k => (1920, 1080, 2),
        WaylandOutput::HiDpi8k => (3840, 2160, 2),
    };
    let runtime_directory = RuntimeDirectory::new(artifact_root)?;
    let runtime_dir = &runtime_directory.address;
    fs::create_dir_all(artifact_root)?;
    let log_path = artifact_root.join("weston-headless.log");

    let seq = NEXT_WESTON_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    let socket = format!("neomacs-infra-weston-{}-{seq}", std::process::id());
    let mut command = Command::new("weston");
    match desktop {
        WestonDesktop::Solid => {
            command
                .arg("--config")
                .arg(crate::crate_root!().join("fixtures/weston-headless.ini"));
        }
        WestonDesktop::DefaultPattern => {
            command.arg("--no-config");
        }
        WestonDesktop::Kiosk => {
            command.arg("--no-config").arg("--shell=kiosk");
        }
    }
    command
        .arg("--backend=headless")
        .arg("--renderer=pixman")
        .arg(format!("--socket={socket}"))
        .arg("--idle-time=0")
        .arg(format!("--width={width}"))
        .arg(format!("--height={height}"))
        .arg(format!("--scale={scale}"))
        // Deliberately no `--fake-seat`.  It only exists in newer weston, and
        // the ubuntu-24.04 runner ships weston 13.0.0, where it is a fatal
        // `unhandled option: --fake-seat` that kills the compositor before it
        // creates its socket -- so the harness's 5s wait lapsed and every
        // Wayland scenario failed at startup rather than composing.
        //
        // Nothing here needs the seat either: the weston backend is used only
        // for composition and geometry scenarios, and the tests that actually
        // synthesise input (`native_scrolling`) run on sway instead.  Measured
        // with weston 15: passing and omitting the flag give identical results
        // across every weston scenario, so the option bought nothing and cost
        // the whole Wayland half of this suite on the runner.  If a scenario
        // ever does need a seat, probe `weston --help` for the option rather
        // than assuming it, or it will break the runner again.
        .arg(format!("--log={}", log_path.display()))
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_parent_death_signal(&mut command);
    let mut child = command.spawn()?;

    let socket_path = runtime_dir.join(&socket);
    match wait_for_path_for_child(&socket_path, &mut child, Duration::from_secs(5))? {
        WaitForPathOutcome::Ready => Ok(DisplaySession {
            child: Some(child),
            env: vec![
                ("XDG_RUNTIME_DIR".to_string(), path_to_string(runtime_dir)),
                ("WAYLAND_DISPLAY".to_string(), socket),
                locale_pin(),
            ],
            cleanup_dir: None,
            runtime_directory: Some(runtime_directory),
            _held_directory: None,
        }),
        WaitForPathOutcome::ChildExited(status) => Err(io::Error::other(format!(
            "weston exited ({status}) before creating Wayland socket {}; log: {}",
            socket_path.display(),
            read_log_tail(&log_path)
        ))),
        WaitForPathOutcome::TimedOut => {
            let _ = child.kill();
            let _ = child.wait();
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "weston did not create Wayland socket {}; log: {}",
                    socket_path.display(),
                    read_log_tail(&log_path)
                ),
            ))
        }
    }
}

/// Log file name a bench session writes below its artifact root. One file per
/// `WestonBenchSession::start` call: a launch retry overwrites it, so the
/// retained log is the attempt that produced the outcome.
pub const WESTON_BENCH_LOG_FILE: &str = "weston-bench.log";

/// Geometry and protocol policy for one [`WestonBenchSession`].
///
/// Reproducibility contract: every field is pinned by the caller (a scenario
/// spec), never inherited from the machine. A bench session therefore renders
/// identically on a developer laptop and on the perf runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WestonBenchConfig {
    pub width: u32,
    pub height: u32,
    /// Also expose the compositor's Xwayland display. Neomacs connects over
    /// Wayland directly; X11-only GNU Emacs builds need this to run beside it
    /// in cross-editor comparisons.
    pub xwayland: bool,
    pub desktop: WestonDesktop,
}

/// One benchmark display session: a headless weston compositor whose whole
/// environment is owned by the caller's artifact root, plus the connection
/// environment clients must receive.
///
/// Ownership: dropping the session kills the compositor and removes its
/// private `XDG_RUNTIME_DIR`. The launch-flake retry policy (fresh compositor
/// per attempt) belongs to the caller: drop and start again.
#[derive(Debug)]
pub struct WestonBenchSession {
    session: DisplaySession,
    wayland_display: String,
    x_display: Option<String>,
    artifact_root: PathBuf,
}

impl WestonBenchSession {
    /// Start one compositor and wait until it can accept clients: the
    /// Wayland socket exists, and when [`WestonBenchConfig::xwayland`] is
    /// set, weston has reported its X server on a display.

    pub fn start(artifact_root: &Path, config: WestonBenchConfig) -> io::Result<Self> {
        if config.width == 0 || config.height == 0 {
            return Err(io::Error::other(
                "bench display dimensions must be positive",
            ));
        }
        fs::create_dir_all(artifact_root)?;
        let runtime_directory = RuntimeDirectory::new(artifact_root)?;
        let runtime_dir = runtime_directory.address.clone();
        let log_path = artifact_root.join(WESTON_BENCH_LOG_FILE);
        let log = neomacs_atomic_publish::create_diagnostic_log(&log_path)?;

        let socket = format!("neomacs-infra-bench-{}", std::process::id());
        let mut command = Command::new("weston");
        match config.desktop {
            WestonDesktop::Solid => {
                command.arg("--config").arg(
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/weston-headless.ini"),
                );
            }
            WestonDesktop::DefaultPattern => {
                command.arg("--no-config");
            }
            WestonDesktop::Kiosk => {
                command.arg("--no-config").arg("--shell=kiosk");
            }
        }
        let child = command
            .arg("--backend=headless")
            // GL exposes the GPU-backed Wayland surface capabilities clients
            // need to select a hardware adapter. Pixman made Neomacs choose
            // llvmpipe even on hosts with a working discrete Vulkan GPU.
            .arg("--renderer=gl")
            // Xwayland is opt-in because only X11 clients need it; when absent
            // the session has no X server to wait for or tear down.
            .args(config.xwayland.then_some("--xwayland"))
            .arg("--width")
            .arg(config.width.to_string())
            .arg("--height")
            .arg(config.height.to_string())
            .arg("--idle-time=0")
            .arg(format!("--socket={socket}"))
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .stdout(Stdio::null())
            // The same log carries weston's own diagnostics and the Xwayland
            // display announcement the wait below parses.
            .stderr(Stdio::from(log))
            .spawn()?;

        let mut pending = PendingBenchSession {
            child: Some(child),
            runtime_directory: Some(runtime_directory),
        };
        let socket_path = runtime_dir.join(&socket);
        let wait_outcome = wait_for_path_for_child(
            &socket_path,
            pending
                .child
                .as_mut()
                .expect("pending bench session owns child"),
            Duration::from_secs(5),
        )?;
        match wait_outcome {
            WaitForPathOutcome::Ready => {}
            WaitForPathOutcome::ChildExited(status) => {
                let _ = pending.child.take();
                return Err(io::Error::other(format!(
                    "weston exited ({status}) before creating Wayland socket {}; log: {}",
                    socket_path.display(),
                    read_log_tail(&log_path)
                )));
            }
            WaitForPathOutcome::TimedOut => {
                pending.kill();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "weston did not create Wayland socket {}; log: {}",
                        socket_path.display(),
                        read_log_tail(&log_path)
                    ),
                ));
            }
        }
        let x_display = if config.xwayland {
            match wait_for_xwayland_display(&log_path, Duration::from_secs(5)) {
                Some(display) => Some(display),
                None => {
                    pending.kill();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "weston did not report an Xwayland display in {}; log: {}",
                            log_path.display(),
                            read_log_tail(&log_path)
                        ),
                    ));
                }
            }
        } else {
            None
        };
        let mut session = pending.into_session();
        session
            .env
            .push(("XDG_RUNTIME_DIR".to_string(), path_to_string(&runtime_dir)));
        session.env.push(("WAYLAND_DISPLAY".to_string(), socket));
        if let Some(display) = &x_display {
            session.env.push(("DISPLAY".to_string(), display.clone()));
        }
        session.env.push(locale_pin());
        let wayland_display = session
            .env
            .iter()
            .find(|(name, _)| name == "WAYLAND_DISPLAY")
            .map(|(_, value)| value.clone())
            .expect("WAYLAND_DISPLAY was just pushed");
        Ok(Self {
            session,
            wayland_display,
            x_display,
            artifact_root: artifact_root.to_path_buf(),
        })
    }

    pub fn env(&self) -> &[(String, String)] {
        &self.session.env
    }

    /// The underlying owned session, so a suite that already consumes a
    /// [`DisplaySession`] can share this compositor instead of starting a
    /// second one for the same comparison.
    pub fn display_session(&self) -> &DisplaySession {
        &self.session
    }

    pub fn wayland_display(&self) -> &str {
        &self.wayland_display
    }

    /// The `:N` display of the session's Xwayland server, when requested.
    pub fn x_display(&self) -> Option<&str> {
        self.x_display.as_deref()
    }

    /// The caller-owned directory holding this session's log.
    pub fn artifact_root(&self) -> &Path {
        &self.artifact_root
    }
}

/// Own every partially-started bench resource until the socket (and optional
/// Xwayland display) hand ownership to a live [`WestonBenchSession`].
#[derive(Debug)]
struct PendingBenchSession {
    child: Option<Child>,
    runtime_directory: Option<RuntimeDirectory>,
}

impl PendingBenchSession {
    fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn into_session(mut self) -> DisplaySession {
        DisplaySession {
            child: self.child.take(),
            env: Vec::new(),
            cleanup_dir: None,
            runtime_directory: self.runtime_directory.take(),
            _held_directory: None,
        }
    }
}

impl Drop for PendingBenchSession {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Poll weston's log for its Xwayland readiness line and return the display.
///
/// Weston prints `xserver listening on display :N` once its embedded X
/// server accepts connections, which is the compositor's own readiness
/// statement — polling it avoids guessing a display number or sleeping.
fn wait_for_xwayland_display(log_path: &Path, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(display) = xwayland_display_from_log(log_path) {
            return Some(display);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn xwayland_display_from_log(log_path: &Path) -> Option<String> {
    let contents = fs::read_to_string(log_path).ok()?;
    const MARKER: &str = "xserver listening on display ";
    let line = contents.lines().rfind(|line| line.contains(MARKER))?;
    let start = line.find(MARKER)? + MARKER.len();
    let display: String = line[start..]
        .chars()
        .take_while(|character| character.is_ascii_digit() || *character == ':')
        .collect();
    (display.starts_with(':') && display.len() > 1).then_some(display)
}

pub fn start_xvfb(artifact_root: &Path) -> io::Result<DisplaySession> {
    start_xvfb_with_size(artifact_root, 1280, 800)
}

/// How the private X server is reached by its clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XTransport {
    /// Loopback TCP only: no filesystem socket below system /tmp.
    Tcp,
    /// The local Unix socket, which is the only transport an X server grants
    /// MIT-SHM on.
    Local,
}

/// An isolated framebuffer large enough for every pixel of a scaled compositor.
pub fn start_xvfb_with_size(
    artifact_root: &Path,
    width: u32,
    height: u32,
) -> io::Result<DisplaySession> {
    start_xvfb_with_transport(artifact_root, width, height, None, XTransport::Tcp)
}

/// An isolated framebuffer with an explicit X server DPI (`Xvfb -dpi N`), e.g.
/// `96` to match Wayland/PGTK logical font resolution (`src/pgtkterm.c:7233`).
pub fn start_xvfb_with_dpi(
    artifact_root: &Path,
    width: u32,
    height: u32,
    dpi: u32,
) -> io::Result<DisplaySession> {
    start_xvfb_with_transport(artifact_root, width, height, Some(dpi), XTransport::Tcp)
}

/// An isolated framebuffer whose clients connect through Xvfb's local Unix
/// socket.
///
/// MIT-SHM is disabled for every non-local transport, and a modern Weston X11
/// backend refuses to enable its output when `xcb_shm_attach` is denied
/// ("Failed to initialize SHM for the X11 output"); Mesa's software GL also
/// loses its shared-memory present path.  Scenarios that run a compositor on
/// this server therefore need the local socket.  The session keeps its own
/// Xauthority cookie and a server-chosen display number, so the socket below
/// /tmp/.X11-unix carries the same isolation as the TCP port.
pub fn start_local_xvfb_with_size(
    artifact_root: &Path,
    width: u32,
    height: u32,
) -> io::Result<DisplaySession> {
    start_xvfb_with_transport(artifact_root, width, height, None, XTransport::Local)
}

// Select only the software ICD already named by the caller. This affects
// clients of an owned Linux Xvfb, never the process-global Vulkan environment.
#[cfg(target_os = "linux")]
fn xvfb_lavapipe_icd(
    driver_files: Option<&std::ffi::OsStr>,
    icd_files: Option<&std::ffi::OsStr>,
    keep_caller_selection: bool,
) -> Option<PathBuf> {
    if keep_caller_selection {
        return None;
    }
    lavapipe_icd([driver_files, icd_files].into_iter().flatten())
}

/// The lavapipe manifest for this architecture that FILES, the values of
/// Vulkan loader variables in order of priority, name first.
#[cfg(target_os = "linux")]
fn lavapipe_icd<'a>(files: impl IntoIterator<Item = &'a std::ffi::OsStr>) -> Option<PathBuf> {
    let architecture = match std::env::consts::ARCH {
        "x86" => "i686",
        architecture => architecture,
    };
    let host_manifest = format!("lvp_icd.{architecture}.json");
    for files in files {
        // Keep the modern loader variable's priority, but never load a
        // foreign-architecture manifest just because it occurs first.
        for name in [host_manifest.as_str(), "lvp_icd.json"] {
            if let Some(path) = std::env::split_paths(files)
                .find(|path| path.file_name() == Some(std::ffi::OsStr::new(name)))
            {
                return Some(path);
            }
        }
    }
    None
}

/// DRIVER alone: with these set, the loader ignores `VK_ADD_DRIVER_FILES` too.
#[cfg(target_os = "linux")]
fn only_vulkan_driver(driver: String) -> Vec<(String, String)> {
    vec![
        ("VK_DRIVER_FILES".to_owned(), driver.clone()),
        ("VK_ICD_FILENAMES".to_owned(), driver),
    ]
}

#[cfg(target_os = "linux")]
fn xvfb_vulkan_environment() -> Vec<(String, String)> {
    let driver_files = std::env::var_os("VK_DRIVER_FILES");
    let icd_files = std::env::var_os("VK_ICD_FILENAMES");
    let keep = std::env::var_os("NEOMACS_XVFB_KEEP_VK_ICD").is_some_and(|value| value == "1");
    let selected = xvfb_lavapipe_icd(driver_files.as_deref(), icd_files.as_deref(), keep);
    if let Some(path) = selected {
        return match path.into_os_string().into_string() {
            Ok(path) => only_vulkan_driver(path),
            Err(_) => {
                eprintln!(
                    "neomacs-infra: owned Xvfb lavapipe ICD path is not UTF-8; keeping caller Vulkan settings"
                );
                Vec::new()
            }
        };
    }
    if !keep {
        eprintln!(
            "neomacs-infra: owned Xvfb has no host-compatible lavapipe ICD entry in VK_DRIVER_FILES or VK_ICD_FILENAMES; keeping caller Vulkan settings"
        );
    }
    Vec::new()
}

fn start_xvfb_with_transport(
    artifact_root: &Path,
    width: u32,
    height: u32,
    dpi: Option<u32>,
    transport: XTransport,
) -> io::Result<DisplaySession> {
    if width == 0 || height == 0 {
        return Err(io::Error::other("Xvfb dimensions must be positive"));
    }
    // Package and GUI tests keep their files, logs and lock files in the
    // caller-provided workspace-local root.  The TCP transport needs no
    // filesystem socket under system /tmp; the local transport does, because
    // that is the only place the X protocol puts it, and only it carries
    // MIT-SHM (see start_local_xvfb_with_size).
    fs::create_dir_all(artifact_root)?;
    // A pid-derived display number collides when a previous server's lock is
    // still on that number (`Server is already active for display N`).
    // `-nolock` is ignored for non-root, so the server picks a free display.
    start_xvfb_on(artifact_root, width, height, dpi, transport)
}

/// Hung-server bound. A dead server is still reported on the next poll.
/// The display number is written only after font and keyboard init
/// (`NotifyParentProcess`). A partial listen set never reaches that write:
/// each rejected display costs another bind-retry cycle, so a longer bound
/// does not finish the scan. The TCP path avoids that scan with
/// `-nolisten inet6`.
const XVFB_DISPLAYFD_BOUND: Duration = Duration::from_secs(30);

fn read_xvfb_display_number(
    receiver: &mpsc::Receiver<(io::Result<usize>, String)>,
    child: &mut Child,
    stdout_path: &Path,
    stderr_path: &Path,
) -> io::Result<u32> {
    read_xvfb_display_number_until(
        receiver,
        child,
        stdout_path,
        stderr_path,
        XVFB_DISPLAYFD_BOUND,
    )
}

fn read_xvfb_display_number_until(
    receiver: &mpsc::Receiver<(io::Result<usize>, String)>,
    child: &mut Child,
    stdout_path: &Path,
    stderr_path: &Path,
    bound: Duration,
) -> io::Result<u32> {
    let deadline = Instant::now() + bound;
    loop {
        match receiver.try_recv() {
            Ok((Ok(0), line)) => {
                return Err(io::Error::other(format!(
                    "Xvfb -displayfd returned no display number ({line:?})"
                )));
            }
            Ok((Ok(_), line)) => {
                let number = line
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| io::Error::other(format!("Xvfb -displayfd returned {line:?}")))?;
                if number > u32::from(u16::MAX) - 6000 {
                    return Err(io::Error::other(format!(
                        "X display {number} has no TCP port"
                    )));
                }
                return Ok(number);
            }
            Ok((Err(error), _)) => return Err(error),
            Err(mpsc::TryRecvError::Empty) => {
                if child.try_wait()?.is_some() {
                    return Err(displayfd_log_error(
                        io::ErrorKind::Other,
                        "Xvfb exited before reporting a display",
                        stdout_path,
                        stderr_path,
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(displayfd_log_error(
                        io::ErrorKind::TimedOut,
                        "Xvfb -displayfd produced no display number",
                        stdout_path,
                        stderr_path,
                    ));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(displayfd_log_error(
                    io::ErrorKind::Other,
                    "Xvfb -displayfd reader exited",
                    stdout_path,
                    stderr_path,
                ));
            }
        }
    }
}

fn displayfd_log_error(
    kind: io::ErrorKind,
    reason: &str,
    stdout_path: &Path,
    stderr_path: &Path,
) -> io::Error {
    io::Error::new(
        kind,
        format!(
            "{reason}; stdout: {}; stderr: {}",
            read_log_tail(stdout_path),
            read_log_tail(stderr_path)
        ),
    )
}

fn xauth_add(authority: &Path, display: &str, cookie: &str) -> io::Result<()> {
    let output = Command::new("xauth")
        .arg("-f")
        .arg(authority)
        .args(["add", display, "MIT-MAGIC-COOKIE-1", cookie])
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "xauth failed for owned display {display}: {diagnostic}"
    )))
}

fn start_xvfb_on(
    artifact_root: &Path,
    width: u32,
    height: u32,
    dpi: Option<u32>,
    transport: XTransport,
) -> io::Result<DisplaySession> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let session_dir = artifact_root.join(format!("xvfb-{}-{nonce}", std::process::id()));
    fs::create_dir(&session_dir)?;
    let mut pending = PendingXvfbSession::new(session_dir.clone());
    set_owner_only_dir_permissions(&session_dir)?;
    let stdout_path = session_dir.join("xvfb.stdout");
    let stderr_path = session_dir.join("xvfb.stderr");
    let authority_path = session_dir.join("Xauthority");
    let mut cookie = [0_u8; 16];
    getrandom::fill(&mut cookie).map_err(|error| {
        io::Error::other(format!("failed to create Xauthority cookie: {error}"))
    })?;
    let cookie = cookie
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    // The server loads every cookie in the file at startup. The client name
    // is added after -displayfd reports the number the server chose.
    xauth_add(&authority_path, "localhost:65535", &cookie)?;
    let mut stdout_log = neomacs_atomic_publish::create_diagnostic_log(&stdout_path)?;
    let stderr = neomacs_atomic_publish::create_diagnostic_log(&stderr_path)?;
    let mut xvfb = Command::new("Xvfb");
    // stdout is the displayfd. The number is one line, then the log copy
    // keeps anything else the server writes.
    xvfb.arg("-displayfd")
        .arg("1")
        .arg("-screen")
        .arg("0")
        .arg(format!("{width}x{height}x24"));
    if let Some(dpi) = dpi {
        xvfb.arg("-dpi").arg(dpi.to_string());
    }
    match transport {
        XTransport::Tcp => {
            // `tcp` is an alias for IPv6 and IPv4. A failed IPv6 bind is retried
            // about twenty times with a one-second sleep, then the listen set
            // is partial and `-displayfd` rejects the display. Clients of this
            // session use IPv4, so IPv6 is not part of the listen set.
            xvfb.arg("-nolisten")
                .arg("unix")
                .arg("-listen")
                .arg("tcp")
                .arg("-nolisten")
                .arg("inet6");
        }
        XTransport::Local => {
            // The local Unix socket is the only MIT-SHM-capable transport;
            // keep the host's TCP ports out of this server entirely.
            xvfb.arg("-nolisten").arg("tcp");
        }
    }
    let mut child = xvfb
        .arg("-nolock")
        // DisplaySession owns the server lifetime. Short-lived probe clients
        // must not reset it while the editor establishes its first connection.
        .arg("-noreset")
        .arg("-auth")
        .arg(&authority_path)
        .current_dir(&session_dir)
        // The server is a daemon and must not inherit the test's stdin.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr))
        .spawn()?;
    let xvfb_stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Xvfb stdout was not piped for -displayfd"))?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(xvfb_stdout);
        let mut line = String::new();
        let read = reader.read_line(&mut line);
        let _ = write!(stdout_log, "{line}");
        let _ = sender.send((read, line));
        let _ = io::copy(&mut reader, &mut stdout_log);
    });
    // Store the child before the displayfd wait. A timeout returns through
    // `?`, and only `PendingXvfbSession::drop` kills and reaps the server.
    pending.child = Some(child);
    let child = pending
        .child
        .as_mut()
        .ok_or_else(|| io::Error::other("Xvfb child was not stored before the displayfd wait"))?;
    let display_number = read_xvfb_display_number(&receiver, child, &stdout_path, &stderr_path)?;
    let (endpoint, display) = match transport {
        XTransport::Tcp => {
            let port_number = u16::try_from(6000 + display_number).map_err(|_| {
                io::Error::other(format!("X display {display_number} has no TCP port"))
            })?;
            (
                format!(
                    "{}",
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_number)
                ),
                format!("127.0.0.1:{display_number}"),
            )
        }
        XTransport::Local => ("local socket".to_string(), format!(":{display_number}")),
    };
    xauth_add(&authority_path, &display, &cookie)?;

    if wait_for_authenticated_x11_display(
        pending
            .child
            .as_mut()
            .expect("pending Xvfb owns its spawned child"),
        &display,
        &authority_path,
        Duration::from_secs(5),
    )? {
        let environment = vec![
            ("DISPLAY".to_string(), display),
            ("XAUTHORITY".to_string(), path_to_string(&authority_path)),
            // Winit 0.31 chooses Wayland before X11 and no longer reads
            // WINIT_UNIX_BACKEND. An inherited desktop socket must never
            // route private Xvfb tests onto the user's display.
            ("WAYLAND_DISPLAY".to_string(), String::new()),
            ("WAYLAND_SOCKET".to_string(), String::new()),
            ("GDK_BACKEND".to_string(), "x11".to_string()),
            locale_pin(),
        ];
        #[cfg(target_os = "linux")]
        let environment = {
            let mut environment = environment;
            environment.extend(xvfb_vulkan_environment());
            environment
        };
        return Ok(pending.into_session(environment));
    }
    let diagnostics = read_log_tail(&stderr_path);
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("Xvfb did not come up on display {display} ({endpoint}); stderr: {diagnostics}"),
    ))
}

/// Own every partially-created Xvfb resource until startup transfers them to
/// a live `DisplaySession`. `std::process::Child` does not reap on drop, so the
/// explicit guard is required on every fallible setup/readiness edge.
struct PendingXvfbSession {
    child: Option<Child>,
    cleanup_dir: Option<PathBuf>,
}

impl PendingXvfbSession {
    fn new(cleanup_dir: PathBuf) -> Self {
        Self {
            child: None,
            cleanup_dir: Some(cleanup_dir),
        }
    }

    fn into_session(mut self, env: Vec<(String, String)>) -> DisplaySession {
        DisplaySession {
            child: self.child.take(),
            env,
            cleanup_dir: self.cleanup_dir.take(),
            runtime_directory: None,
            _held_directory: None,
        }
    }
}

impl Drop for PendingXvfbSession {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(cleanup_dir) = self.cleanup_dir.take() {
            let _ = fs::remove_dir_all(cleanup_dir);
        }
    }
}

/// Start a headless sway compositor for scenarios that synthesise input.
///
/// `artifact_root` is the caller-owned directory that holds the session's
/// artifacts; sway's config and log land beside them, and the directory
/// doubles as the XDG runtime (addressed through /proc so long checkout
/// paths cannot exceed sockaddr_un's limit).  `config` is sway
/// configuration text — resolution, seats, and focus policy are scenario
/// policy, not harness mechanics. Software rendering is the portable default;
/// set `NEOMACS_GUI_SWAY_RENDERER=gles2` (and, if needed,
/// `WLR_RENDER_DRM_DEVICE`) for hardware performance measurements.

pub fn start_sway(artifact_root: &Path, config: &str) -> io::Result<DisplaySession> {
    fs::create_dir_all(artifact_root)?;
    set_owner_only_dir_permissions(artifact_root)?;
    let config_path = artifact_root.join("sway.conf");
    #[expect(
        clippy::disallowed_methods,
        reason = "Private Sway config and renderer request for a compositor this function starts. The files are not a shared published artifact."
    )]
    fs::write(&config_path, config)?;
    let log_path = artifact_root.join("sway.log");
    let log = neomacs_atomic_publish::create_diagnostic_log(&log_path)?;
    let held_directory = fs::File::open(artifact_root)?;
    #[cfg(target_os = "linux")]
    let runtime = {
        use std::os::fd::AsRawFd;
        format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            held_directory.as_raw_fd()
        )
    };
    #[cfg(not(target_os = "linux"))]
    let runtime = artifact_root.to_string_lossy().into_owned();

    let program = std::env::var_os("NEOMACS_GUI_SWAY").unwrap_or_else(|| "sway".into());
    let renderer =
        std::env::var("NEOMACS_GUI_SWAY_RENDERER").unwrap_or_else(|_| "pixman".to_owned());
    #[expect(
        clippy::disallowed_methods,
        reason = "Private Sway config and renderer request for a compositor this function starts. The files are not a shared published artifact."
    )]
    fs::write(artifact_root.join("sway-renderer-request"), &renderer)?;
    let mut pending = PendingCompositorChild::default();
    let child = Command::new(&program)
        .args(["--unsupported-gpu", "--config"])
        .arg(&config_path)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", &renderer)
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;
    pending.child = Some(child);

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if pending
            .child
            .as_mut()
            .expect("pending sway owns its child")
            .try_wait()?
            .is_some()
        {
            return Err(io::Error::other(format!(
                "sway exited early: {}",
                read_log_tail(&log_path)
            )));
        }
        if let Some(socket) = fs::read_dir(artifact_root)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                matches!(name, Some(n) if n.starts_with("wayland-") && !n.ends_with(".lock"))
            })
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        {
            return Ok(pending.into_session(
                vec![
                    ("XDG_RUNTIME_DIR".to_string(), runtime),
                    ("WAYLAND_DISPLAY".to_string(), socket),
                    locale_pin(),
                ],
                held_directory,
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "sway socket absent below {}: {}",
                    artifact_root.display(),
                    read_log_tail(&log_path)
                ),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Own a partially-started compositor child until its socket appears and
/// ownership transfers into a [`DisplaySession`].
#[derive(Default)]
struct PendingCompositorChild {
    child: Option<Child>,
}

impl PendingCompositorChild {
    fn into_session(mut self, env: Vec<(String, String)>, held: fs::File) -> DisplaySession {
        DisplaySession {
            child: self.child.take(),
            env,
            cleanup_dir: None,
            runtime_directory: None,
            _held_directory: Some(held),
        }
    }
}

impl Drop for PendingCompositorChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Start a private headless `labwc` compositor for tests that require
/// protocols Weston omits (such as `xdg-toplevel-icon-v1`).
///
/// Each call creates an isolated [`RuntimeDirectory`] addressed via `/proc` on
/// Linux so concurrent test processes never collide on `WAYLAND_DISPLAY` or
/// exceed `sockaddr_un`'s path limit. Dropping the returned [`DisplaySession`]
/// kills `labwc`, reaps it, and removes its private runtime directory.

pub fn start_labwc_headless(artifact_root: &Path) -> io::Result<DisplaySession> {
    fs::create_dir_all(artifact_root)?;
    let runtime_directory = RuntimeDirectory::new(artifact_root)?;
    let runtime_dir = runtime_directory.address.clone();
    let log_path = artifact_root.join("labwc-headless.log");
    let log = neomacs_atomic_publish::create_diagnostic_log(&log_path)?;
    let program = std::env::var_os("NEOMACS_GUI_LABWC").unwrap_or_else(|| "labwc".into());

    let mut pending = PendingCompositorChild::default();
    let mut command = Command::new(&program);
    command
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    configure_parent_death_signal(&mut command);
    pending.child = Some(command.spawn()?);

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = pending
            .child
            .as_mut()
            .expect("pending labwc owns its child")
            .try_wait()?
        {
            return Err(io::Error::other(format!(
                "labwc exited ({status}) before creating Wayland socket; log: {}",
                read_log_tail(&log_path)
            )));
        }
        if let Some(socket) = fs::read_dir(&runtime_directory.path)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                matches!(name, Some(n) if n.starts_with("wayland-") && !n.ends_with(".lock"))
            })
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        {
            return Ok(DisplaySession {
                child: pending.child.take(),
                env: vec![
                    ("XDG_RUNTIME_DIR".to_string(), path_to_string(&runtime_dir)),
                    ("WAYLAND_DISPLAY".to_string(), socket),
                    locale_pin(),
                ],
                cleanup_dir: None,
                runtime_directory: Some(runtime_directory),
                _held_directory: None,
            });
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "labwc socket absent below {}: {}",
                    runtime_directory.path.display(),
                    read_log_tail(&log_path)
                ),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_authenticated_x11_display(
    child: &mut Child,
    display: &str,
    authority: &Path,
    timeout: Duration,
) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Ok(false);
        }
        // A TCP listener can belong to another session, and listening alone
        // does not establish X11 readiness. Our fresh cookie identifies this
        // server. xdpyinfo is also used by the real session contract test.
        let mut probe = Command::new("xdpyinfo")
            .env("DISPLAY", display)
            .env("XAUTHORITY", authority)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let probe_deadline = deadline.min(Instant::now() + Duration::from_millis(250));
        let ready = (|| -> io::Result<bool> {
            while Instant::now() < probe_deadline {
                if let Some(status) = probe.try_wait()? {
                    return Ok(status.success());
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(false)
        })();
        // Reap on success, timeout, and I/O error alike; Child has no Drop
        // cleanup. kill is harmless after try_wait has reaped an exited probe.
        let _ = probe.kill();
        let _ = probe.wait();
        if ready? {
            return Ok(child.try_wait()?.is_none());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(false)
}

#[derive(Debug, PartialEq, Eq)]
enum WaitForPathOutcome {
    Ready,
    ChildExited(std::process::ExitStatus),
    TimedOut,
}

fn wait_for_path_for_child(
    path: &Path,
    child: &mut Child,
    timeout: Duration,
) -> io::Result<WaitForPathOutcome> {
    let start = Instant::now();
    loop {
        if path.exists() {
            return Ok(WaitForPathOutcome::Ready);
        }
        if let Some(status) = child.try_wait()? {
            return Ok(if path.exists() {
                WaitForPathOutcome::Ready
            } else {
                WaitForPathOutcome::ChildExited(status)
            });
        }
        if start.elapsed() >= timeout {
            return Ok(if path.exists() {
                WaitForPathOutcome::Ready
            } else {
                WaitForPathOutcome::TimedOut
            });
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn set_owner_only_dir_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn read_log_tail(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(contents) => contents
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | "),
        Err(err) => format!("failed to read {}: {err}", path.display()),
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The locale every display session pins into its environment.  A session
/// started under the C locale leaks coding-default divergence between the
/// editors (the mode line's mule-info renders GNU `=--` vs Neomacs `U==`
/// before the engine fix, and font/coding behavior still follows the
/// ambient locale elsewhere), and a runner that comes up without LANG puts
/// every scenario there.  `LC_ALL` outranks LANG/LANGUAGE in POSIX
/// precedence, so one assignment pins every consumer of the session env.
fn locale_pin() -> (String, String) {
    ("LC_ALL".to_string(), "C.UTF-8".to_string())
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "test module: scratch files under a tempdir"
)]
mod displayfd_tests {
    use super::*;

    fn log_pair(dir: &Path, stdout: &str, stderr: &str) -> (PathBuf, PathBuf) {
        let stdout_path = dir.join("xvfb.stdout");
        let stderr_path = dir.join("xvfb.stderr");
        fs::write(&stdout_path, stdout).expect("stdout log");
        fs::write(&stderr_path, stderr).expect("stderr log");
        (stdout_path, stderr_path)
    }

    #[test]
    fn displayfd_timeout_includes_log_tails_and_does_not_retry() {
        let root = tempfile::tempdir().expect("artifact root");
        let (stdout_path, stderr_path) =
            log_pair(root.path(), "stdout-tail-marker\n", "stderr-tail-marker\n");
        let mut child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sleep");
        let (_sender, receiver) = mpsc::channel();
        let started = Instant::now();
        let error = read_xvfb_display_number_until(
            &receiver,
            &mut child,
            &stdout_path,
            &stderr_path,
            Duration::from_millis(80),
        )
        .expect_err("a silent server hits the hung bound");
        let elapsed = started.elapsed();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(
            message.contains("Xvfb -displayfd produced no display number"),
            "{message}"
        );
        assert!(message.contains("stdout-tail-marker"), "{message}");
        assert!(message.contains("stderr-tail-marker"), "{message}");
        assert!(
            elapsed < Duration::from_secs(2),
            "the supplied bound is the only wait, elapsed {elapsed:?}"
        );
    }

    #[test]
    fn displayfd_child_exit_returns_before_the_hung_bound() {
        let root = tempfile::tempdir().expect("artifact root");
        let (stdout_path, stderr_path) =
            log_pair(root.path(), "exit-stdout-marker\n", "exit-stderr-marker\n");
        let mut child = Command::new("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("true");
        let observe = Instant::now() + Duration::from_secs(2);
        while child.try_wait().expect("poll true").is_none() {
            assert!(Instant::now() < observe, "true did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        let (_sender, receiver) = mpsc::channel();
        let started = Instant::now();
        let error = read_xvfb_display_number_until(
            &receiver,
            &mut child,
            &stdout_path,
            &stderr_path,
            XVFB_DISPLAYFD_BOUND,
        )
        .expect_err("a dead server is reported at once");
        let elapsed = started.elapsed();
        assert_ne!(error.kind(), io::ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(
            message.contains("Xvfb exited before reporting a display"),
            "{message}"
        );
        assert!(message.contains("exit-stdout-marker"), "{message}");
        assert!(message.contains("exit-stderr-marker"), "{message}");
        assert!(
            elapsed < Duration::from_secs(1),
            "child exit must not wait out the hung-server bound, elapsed {elapsed:?}"
        );
    }

    #[test]
    fn displayfd_timeout_kills_and_reaps_the_owned_child() {
        let root = tempfile::tempdir().expect("artifact root");
        let (stdout_path, stderr_path) = log_pair(root.path(), "", "");
        let child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sleep");
        let pid = child.id();
        let mut pending = PendingXvfbSession::new(root.path().to_path_buf());
        pending.child = Some(child);
        let (_sender, receiver) = mpsc::channel();
        let error = read_xvfb_display_number_until(
            &receiver,
            pending
                .child
                .as_mut()
                .expect("the session owns the child before the wait"),
            &stdout_path,
            &stderr_path,
            Duration::from_millis(80),
        )
        .expect_err("a silent server hits the hung bound");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        drop(pending);
        let probe = Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .expect("kill -0");
        assert!(
            !probe.success(),
            "pid {pid} is still alive after the session guard dropped"
        );
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "test module: scratch files under a tempdir"
)]
mod wait_for_path_tests {
    use super::*;

    #[test]
    fn wait_for_path_for_child_exits_early_when_child_terminates() {
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("never-created.sock");
        let mut child = Command::new("false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn false");
        let started = Instant::now();
        let outcome = wait_for_path_for_child(&missing, &mut child, Duration::from_secs(5))
            .expect("wait_for_path_for_child");
        let elapsed = started.elapsed();
        match outcome {
            WaitForPathOutcome::ChildExited(status) => {
                assert!(!status.success(), "expected non-zero exit status: {status}");
            }
            other => panic!("expected ChildExited, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(1),
            "exited child must not burn the 5s timeout, elapsed {elapsed:?}"
        );
    }

    #[test]
    fn wait_for_path_for_child_returns_ready_when_path_exists() {
        let root = tempfile::tempdir().expect("tempdir");
        let socket = root.path().join("ready.sock");
        fs::write(&socket, "").expect("create path");
        let mut child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let outcome = wait_for_path_for_child(&socket, &mut child, Duration::from_secs(5))
            .expect("wait_for_path_for_child");
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(outcome, WaitForPathOutcome::Ready);
    }

    #[test]
    fn wait_for_path_for_child_times_out_for_silent_live_child() {
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("still-missing.sock");
        let mut child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let outcome = wait_for_path_for_child(&missing, &mut child, Duration::from_millis(80))
            .expect("wait_for_path_for_child");
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(outcome, WaitForPathOutcome::TimedOut);
    }
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn weston_available() -> bool {
        Command::new("weston")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn bench_session_starts_and_env_carries_the_socket() {
        if !weston_available() {
            return;
        }
        let root = tempfile::tempdir().expect("temp artifact root");
        let session = WestonBenchSession::start(
            root.path(),
            WestonBenchConfig {
                width: 800,
                height: 600,
                xwayland: true,
                desktop: WestonDesktop::Solid,
            },
        )
        .expect("bench session starts");
        assert!(
            session
                .wayland_display()
                .starts_with("neomacs-infra-bench-")
        );
        let display = session.x_display().expect("xwayland display reported");
        assert!(display.starts_with(':'));
        let env: BTreeMap<&str, &str> = session
            .env()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(env.get("WAYLAND_DISPLAY"), Some(&session.wayland_display()));
        assert_eq!(env.get("DISPLAY"), Some(&display));
        assert!(env.get("XDG_RUNTIME_DIR").is_some_and(|p| !p.is_empty()));
        assert_eq!(env.get("LC_ALL"), Some(&"C.UTF-8"));
        assert!(root.path().join(WESTON_BENCH_LOG_FILE).is_file());
        drop(session);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod xvfb_vulkan_tests {
    use super::xvfb_lavapipe_icd;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn owned_xvfb_prefers_driver_list_lavapipe_over_other_icds_and_legacy_list() {
        let architecture = match std::env::consts::ARCH {
            "x86" => "i686",
            architecture => architecture,
        };
        let host = format!("/mesa/lvp_icd.{architecture}.json");
        let driver = format!("/mesa/intel_icd.json:{host}:/mesa/radeon_icd.json");
        let legacy = format!("/legacy/lvp_icd.{architecture}.json");
        let generic_first = format!("/mesa/intel_icd.json:/mesa/lvp_icd.json:{host}");
        assert_eq!(
            xvfb_lavapipe_icd(
                Some(OsStr::new(&generic_first)),
                Some(OsStr::new(&legacy)),
                false,
            ),
            Some(PathBuf::from(&host))
        );
        assert_eq!(
            xvfb_lavapipe_icd(Some(OsStr::new(&driver)), Some(OsStr::new(&legacy)), false),
            Some(PathBuf::from(&host))
        );
        assert_eq!(
            xvfb_lavapipe_icd(
                Some(OsStr::new("/mesa/intel_icd.json")),
                Some(OsStr::new(&legacy)),
                false,
            ),
            Some(PathBuf::from(&legacy))
        );
        // A generic entry in the modern variable still wins over the
        // architecture-specific entry in the legacy variable.
        assert_eq!(
            xvfb_lavapipe_icd(
                Some(OsStr::new("/mesa/lvp_icd.json")),
                Some(OsStr::new(&legacy)),
                false,
            ),
            Some(PathBuf::from("/mesa/lvp_icd.json"))
        );
    }

    #[test]
    fn owned_xvfb_foreign_first_prefers_host_architecture_manifest() {
        let architecture = match std::env::consts::ARCH {
            "x86" => "i686",
            architecture => architecture,
        };
        let foreign = if architecture == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        };
        let host = PathBuf::from(format!("/mesa/lvp_icd.{architecture}.json"));
        let files = std::env::join_paths([
            PathBuf::from(format!("/foreign/lvp_icd.{foreign}.json")),
            PathBuf::from("/generic/lvp_icd.json"),
            host.clone(),
        ])
        .unwrap();
        assert_eq!(xvfb_lavapipe_icd(Some(&files), None, false), Some(host));
    }

    #[test]
    fn owned_xvfb_foreign_architecture_only_leaves_caller_selection_untouched() {
        let architecture = match std::env::consts::ARCH {
            "x86" => "i686",
            architecture => architecture,
        };
        let foreign = if architecture == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        };
        let files = format!("/foreign/lvp_icd.{foreign}.json");
        assert_eq!(
            xvfb_lavapipe_icd(Some(OsStr::new(&files)), None, false),
            None
        );
        assert_eq!(
            xvfb_lavapipe_icd(None, Some(OsStr::new(&files)), false),
            None
        );
    }

    #[test]
    fn owned_xvfb_without_lavapipe_leaves_caller_selection_untouched() {
        for driver in [
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("/mesa/intel_icd.json")),
            Some(OsStr::new(
                "/mesa/not_lvp_icd.json:/mesa/lvp_icd..json:/mesa/lvp_icd.x86_64.json.bak",
            )),
        ] {
            assert_eq!(xvfb_lavapipe_icd(driver, None, false), None);
        }
    }

    #[test]
    fn owned_xvfb_opt_out_keeps_mixed_caller_lists_unchanged() {
        assert_eq!(
            xvfb_lavapipe_icd(
                Some(OsStr::new("/mesa/intel_icd.json:/mesa/lvp_icd.x86_64.json")),
                Some(OsStr::new("/legacy/lvp_icd.aarch64.json")),
                true,
            ),
            None
        );
    }
}
