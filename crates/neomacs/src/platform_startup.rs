//! Platform startup, process lifecycle, and OS-specific bootstrap hooks for
//! the `neomacs` frontend.
//!
//! Keeps `main.rs` free of scattered `#[cfg(unix)]` / `#[cfg(windows)]` /
//! `#[cfg(target_os = ...)]` branches for stack limits, C locale setup,
//! allocator slack purging, huge-page collapse, Wayland/macOS connection
//! defaults, cancelled-startup fast exit, and TTY platform state.

use neovm_core::emacs_core::eval::Context;

/// Extra top window chrome reserved above text lines for a default GUI frame.
///
/// On macOS, the menu bar lives in the global screen menu bar
/// (`[NSApp setMainMenu:]`) and the tool bar lives in the window's external
/// `NSToolbar` (GNU Emacs 31.1 `src/nsfns.m:599-623, 723-771, 3604-3607`),
/// so neither reserves client-view height inside the initial frame.
/// Elsewhere, reserve a one-line menu bar (`char_height`) plus the
/// icon-height tool bar.
pub(super) fn extra_top_chrome_px(char_height: f32, font_pixel_size: f32) -> f32 {
    std::cfg_select! {
        target_os = "macos" => {
            let _ = (char_height, font_pixel_size);
            0.0
        }
        _ => {
            let tool_bar =
                neovm_core::window::default_gui_tool_bar_line_height(font_pixel_size) as f32;
            char_height + tool_bar
        }
    }
}

/// Apply platform-specific display identity defaults observed right after
/// opening a native GUI connection.
pub(super) fn observe_gui_connection_platform_defaults(
    identity: &neomacs_display_protocol::GraphicalDisplayIdentity,
    font_observer: &neomacs_display_runtime::font_defaults::FontDefaultsObserver,
) {
    std::cfg_select! {
        target_os = "linux" => {
            identity.observe_font_render_options(
                font_observer.initial_raster_options().desktop_options(),
            );
        }
        target_os = "macos" => {
            let _ = font_observer;
            if let Some(width) =
                neomacs_display_runtime::font_defaults::native_scroll_bar_default_width_px()
            {
                identity.observe_default_scroll_bar_width_px(width);
            }
        }
        _ => {
            let _ = (identity, font_observer);
        }
    }
}

/// Return the initial desktop font-render options snapshot that Linux Wayland
/// queues before the native render loop can paint.
pub(super) fn initial_wayland_font_render_options(
    backend: neomacs_display_protocol::GraphicalBackend,
    font_observer: &neomacs_display_runtime::font_defaults::FontDefaultsObserver,
) -> Option<neomacs_display_protocol::DesktopFontRenderOptions> {
    std::cfg_select! {
        target_os = "linux" => {
            (backend == neomacs_display_protocol::GraphicalBackend::Wayland)
                .then(|| font_observer.initial_raster_options().desktop_options())
        }
        _ => {
            let _ = (backend, font_observer);
            None
        }
    }
}

std::cfg_select! {
    target_os = "linux" => {
        pub(super) type FontRenderChangeMessage =
            neomacs_font_materializer::fontconfig::SurfaceFontOptions;

        pub(super) fn take_font_render_changes(
            font_observer: &mut neomacs_display_runtime::font_defaults::FontDefaultsObserver,
        ) -> crossbeam_channel::Receiver<FontRenderChangeMessage> {
            font_observer.take_raster_changes()
        }

        pub(super) fn into_desktop_font_render_options(
            message: FontRenderChangeMessage,
        ) -> neomacs_display_protocol::DesktopFontRenderOptions {
            message.desktop_options()
        }
    }
    _ => {
        pub(super) type FontRenderChangeMessage =
            neomacs_display_protocol::DesktopFontRenderOptions;

        pub(super) fn take_font_render_changes(
            _font_observer: &mut neomacs_display_runtime::font_defaults::FontDefaultsObserver,
        ) -> crossbeam_channel::Receiver<FontRenderChangeMessage> {
            crossbeam_channel::never()
        }

        pub(super) fn into_desktop_font_render_options(
            message: FontRenderChangeMessage,
        ) -> neomacs_display_protocol::DesktopFontRenderOptions {
            message
        }
    }
}

/// One-shot release of the dirty pages startup churned through, now that the
/// image is instantiated and the big free waves are over. With deferred decay
/// (see `JEMALLOC_CONFIG`) jemalloc would only purge lazily on later
/// allocation ticks — an idle session would sit on the slack indefinitely.
pub(super) fn jemalloc_release_startup_slack() {
    std::cfg_select! {
        all(
            target_os = "linux",
            any(feature = "platform-allocator", feature = "jemalloc"),
        ) => {
            // MALLCTL_ARENAS_ALL is 4096 in jemalloc's public mallctl namespace.
            let name = c"arena.4096.purge";
            // SAFETY: a valid NUL-terminated mallctl command with no in/out params.
            unsafe {
                tikv_jemalloc_sys::mallctl(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                );
            }
        }
        _ => {}
    }
}

/// Apply an explicit CLI `-d`/`--display` target before any background
/// threads spawn (`text_huge_pages`, tracing) so winit's `XOpenDisplay(NULL)`
/// / Wayland socket lookup and X11 DPI/geometry helpers see the requested
/// display.
///
/// # Safety
/// The caller must guarantee the process is single-threaded and no threads or
/// forks have occurred yet.
pub(super) unsafe fn apply_explicit_display_before_threads(
    active: bool,
    explicit_display: Option<&str>,
) -> Option<neomacs_display_runtime::display_identity::ExplicitDisplayRequest> {
    std::cfg_select! {
        target_os = "linux" => {
            if active {
                // SAFETY: caller guarantees single-threaded startup before threads/fork.
                unsafe {
                    neomacs_display_runtime::display_identity::apply_explicit_display_before_threads(
                        explicit_display,
                    )
                }
            } else {
                None
            }
        }
        _ => {
            let _ = (active, explicit_display);
            None
        }
    }
}

/// Working directory captured once at process startup before `--chdir` or
/// platform home-directory switching can change it (GNU `original_pwd`).
#[derive(Debug)]
pub(super) enum LaunchDirectory {
    Path(std::path::PathBuf),
    /// Fallback `O_DIRECTORY | O_CLOEXEC` descriptor on macOS when `getcwd`
    /// fails (for example, an execute-only ancestor directory).
    #[cfg(target_os = "macos")]
    Fd(std::os::fd::OwnedFd),
    Unavailable,
}

impl LaunchDirectory {
    pub(super) fn capture() -> Self {
        match std::env::current_dir() {
            Ok(path) => Self::Path(path),
            Err(_) => Self::capture_fd_fallback(),
        }
    }

    pub(super) fn as_path(&self) -> Option<&std::path::Path> {
        match self {
            Self::Path(path) => Some(path.as_path()),
            #[cfg(target_os = "macos")]
            Self::Fd(_) => None,
            Self::Unavailable => None,
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_fd_fallback() -> Self {
        use std::os::fd::FromRawFd;

        // SAFETY: `c"."` is a valid NUL-terminated path; `O_CLOEXEC` ensures
        // the directory descriptor never leaks into exec'd children.
        let fd = unsafe {
            libc::open(
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Self::Unavailable
        } else {
            // SAFETY: `open` returned a fresh descriptor owned exclusively here.
            Self::Fd(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn capture_fd_fallback() -> Self {
        Self::Unavailable
    }
}

/// Resolve `name` relative to `base` lexically (eliminating `.` and `..`),
/// mirroring GNU `expand-file-name` without touching the filesystem.
pub(super) fn expand_relative_path(
    base: &std::path::Path,
    name: &std::path::Path,
) -> std::path::PathBuf {
    let mut expanded = base.to_path_buf();
    for component in name.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                expanded.pop();
            }
            other => expanded.push(other),
        }
    }
    expanded
}

/// Why a relative startup override could not be absolutized before changing
/// directories.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RelativeOverrideError {
    MissingBaseDirectory,
}

/// Absolutize a startup path override (`--dump-file` or `NEOMACS_RUNTIME_ROOT`)
/// before switching directories, preserving `..` components so filesystem
/// traversal across symlinks matches opening the relative path directly.
/// Returns `Err(RelativeOverrideError::MissingBaseDirectory)` if `path` is
/// relative and no base directory is available, signaling the caller not to
/// change directories.
#[cfg(any(target_os = "macos", test))]
pub(super) fn resolve_relative_override(
    path: &std::path::Path,
    base: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, RelativeOverrideError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let base = base.ok_or(RelativeOverrideError::MissingBaseDirectory)?;
    Ok(base.join(path))
}

/// Which directory the editor starts in, decided by the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartDirectory {
    /// Stay in the current directory.
    Inherited,
    /// The platform may choose another one.
    PlatformDefault,
}

/// Outcome of applying platform start-directory policy at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StartDirectoryTransition {
    /// Process stayed in its inherited working directory.
    Stayed,
    /// Process switched to the platform default directory (macOS Finder /
    /// non-terminal interactive startup).
    #[cfg(any(target_os = "macos", test))]
    Moved {
        /// The launch directory left behind, when known, so relative paths
        /// resolved later (such as `NEOMACS_LOG_FILE`) stay in it.
        left_directory: Option<std::path::PathBuf>,
    },
}

impl StartDirectoryTransition {
    pub(super) fn log_directory(&self) -> neovm_core::logging::LogDirectory<'_> {
        match self {
            Self::Stayed => neovm_core::logging::LogDirectory::CurrentWorkingDir,
            #[cfg(any(target_os = "macos", test))]
            Self::Moved {
                left_directory: None,
            } => neovm_core::logging::LogDirectory::CurrentWorkingDir,
            #[cfg(any(target_os = "macos", test))]
            Self::Moved {
                left_directory: Some(directory),
            } => neovm_core::logging::LogDirectory::Base(directory.as_path()),
        }
    }
}

/// Pure decision plan for the macOS home-directory transition before any
/// filesystem or environment mutation occurs.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MacOsStartDirectoryPlan {
    Stay,
    MoveToHome {
        resolved_dump_file: Option<std::path::PathBuf>,
        resolved_runtime_root: Option<std::path::PathBuf>,
        left_directory: Option<std::path::PathBuf>,
    },
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn plan_macos_home_transition(
    start: StartDirectory,
    stdin_is_terminal: bool,
    base: Option<&std::path::Path>,
    env_log_file_is_relative: bool,
    dump_file: Option<&std::path::Path>,
    runtime_root: Option<&std::ffi::OsStr>,
) -> MacOsStartDirectoryPlan {
    if start == StartDirectory::Inherited || stdin_is_terminal {
        return MacOsStartDirectoryPlan::Stay;
    }
    if base.is_none() && env_log_file_is_relative {
        return MacOsStartDirectoryPlan::Stay;
    }
    let resolved_dump_file = match dump_file {
        Some(path) => match resolve_relative_override(path, base) {
            Ok(abs) => Some(abs),
            Err(RelativeOverrideError::MissingBaseDirectory) => {
                return MacOsStartDirectoryPlan::Stay;
            }
        },
        None => None,
    };
    let resolved_runtime_root = match runtime_root {
        Some(raw) if !raw.is_empty() && std::path::Path::new(raw).is_relative() => {
            match resolve_relative_override(std::path::Path::new(raw), base) {
                Ok(abs) => Some(abs),
                Err(RelativeOverrideError::MissingBaseDirectory) => {
                    return MacOsStartDirectoryPlan::Stay;
                }
            }
        }
        _ => None,
    };
    MacOsStartDirectoryPlan::MoveToHome {
        resolved_dump_file,
        resolved_runtime_root,
        left_directory: base.map(std::path::Path::to_path_buf),
    }
}

/// Move to the directory the editor starts in, before Lisp reads it.
///
/// On macOS, an interactive start whose standard input is not a terminal, such
/// as one from Finder, starts in the home directory (GNU `src/emacs.c:2052-2078`).
/// GNU's `get_homedir` runs there before Lisp has an environment, so it does
/// not see `HOME` and takes the directory from the user database.
///
/// Relative `--dump-file` and `NEOMACS_RUNTIME_ROOT` overrides were named
/// relative to the launch directory, so both are absolutized before moving
/// home; if either cannot be resolved, startup stays in the inherited
/// directory rather than loading from the wrong location. It also stays when
/// a relative log file would lose its directory.
///
/// Returns whether the process stayed or moved, along with the directory it
/// left for relative names that are resolved later.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::set_var` when absolutizing a relative
/// `NEOMACS_RUNTIME_ROOT`).
pub(super) unsafe fn enter_start_directory(
    start: StartDirectory,
    launch_directory: &LaunchDirectory,
    dump_file: Option<&mut std::path::PathBuf>,
) -> StartDirectoryTransition {
    std::cfg_select! {
        target_os = "macos" => {
            use std::io::IsTerminal;

            if start == StartDirectory::Inherited || std::io::stdin().is_terminal() {
                return StartDirectoryTransition::Stayed;
            }
            // SAFETY: `getuid` has no preconditions and cannot fail.
            let uid = unsafe { libc::getuid() };
            let Some(home) = neovm_value::system_vocab::posix_lookup::lookup_user_home(uid) else {
                return StartDirectoryTransition::Stayed;
            };
            let current = std::env::current_dir().ok();
            let base = current.as_deref().or_else(|| launch_directory.as_path());
            let runtime_root = std::env::var_os("NEOMACS_RUNTIME_ROOT");

            let MacOsStartDirectoryPlan::MoveToHome {
                resolved_dump_file,
                resolved_runtime_root,
                left_directory,
            } = plan_macos_home_transition(
                start,
                false,
                base,
                neovm_core::logging::env_log_file_is_relative(),
                dump_file.as_deref().map(std::path::PathBuf::as_path),
                runtime_root.as_deref(),
            )
            else {
                return StartDirectoryTransition::Stayed;
            };

            if let (Some(slot), Some(abs)) = (dump_file, resolved_dump_file) {
                *slot = abs;
            }
            if let Some(abs_root) = resolved_runtime_root {
                // SAFETY: caller guarantees this process is single-threaded.
                unsafe { std::env::set_var("NEOMACS_RUNTIME_ROOT", abs_root) };
            }
            // GNU also stays where it is when this fails.
            if std::env::set_current_dir(&home).is_err() {
                return StartDirectoryTransition::Stayed;
            }
            StartDirectoryTransition::Moved { left_directory }
        }
        _ => {
            let _ = (start, launch_directory, dump_file);
            StartDirectoryTransition::Stayed
        }
    }
}

/// Collapse the text segment onto transparent huge pages in a background
/// thread on Linux (no-op elsewhere).
pub(super) fn start_text_huge_pages_collapse() {
    std::cfg_select! {
        target_os = "linux" => {
            super::text_huge_pages::start_background_collapse();
        }
        _ => {}
    }
}

/// Perform platform-specific TTY console initialization before the outer
/// command loop enters live TTY I/O.
pub(super) fn initialize_tty_platform_state(evaluator: &mut Context) {
    std::cfg_select! {
        windows => {
            super::tty_init::initialize_w32_console_state(evaluator);
        }
        _ => {
            let _ = evaluator;
        }
    }
}

/// Install the allocator sampler for GC memory telemetry when compiled with
/// `feature = "gc-memory-telemetry"`.
pub(super) fn install_gc_memory_allocator_sampler() {
    std::cfg_select! {
        feature = "gc-memory-telemetry" => {
            neovm_core::tagged::gc::memory_telemetry::set_allocator_sampler(
                super::gc_memory_allocator::sample,
            );
        }
        _ => {}
    }
}

/// Terminate immediately after a cancelled GUI startup without running
/// foreign-library finalizers that can deadlock with blocked driver workers.
pub(super) fn exit_cancelled_gui_startup(status: i32) -> ! {
    // Normal exit runs foreign-library finalizers. Vulkan's loader_release
    // locks the same mutex as driver discovery, so a cancelled, blocked worker
    // can deadlock exit itself. Native cleanup has already run on its owner
    // thread. Do not acquire stdio locks here: a still-running preparation
    // worker could hold one. Diagnostics already emitted remain available.
    std::cfg_select! {
        unix => {
            // SAFETY: `_exit` terminates this process without calling library finalizers.
            unsafe { libc::_exit(status) }
        }
        windows => {
            // CRT _exit can still enter DLL detach callbacks through ExitProcess.
            // TerminateProcess avoids a loader-lock deadlock in an abandoned driver.
            // SAFETY: the handle names this process; termination closes its handles.
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                    status as u32,
                );
            }
            std::process::abort()
        }
        _ => {
            std::process::exit(status)
        }
    }
}

std::cfg_select! {
    unix => {
        /// Raise the main thread stack rlimit up to 128 MiB, capped by the room
        /// the kernel left below the main stack at exec
        /// (`neovm_core::emacs_core::eval::raise_main_stack_rlimit`).
        pub(super) fn increase_stack_limit() {
            const TARGET_STACK_MB: usize = 128;
            neovm_core::emacs_core::eval::raise_main_stack_rlimit(TARGET_STACK_MB * 1024 * 1024);
        }

        /// Initialize the C library locale from the environment, matching GNU
        /// Emacs's `emacs.c` `main()`: call `setlocale (LC_ALL, "")` (unless
        /// `LC_ALL` is `"C"`) followed by `fixup_locale ()`, which forces
        /// `LC_NUMERIC` back to `"C"`.
        pub(super) fn initialize_system_locale() {
            // GNU skips `setlocale` when `LC_ALL == "C"` (emacs.c:1646-1648).
            let lc_all_is_c = std::env::var_os("LC_ALL")
                .map(|v| v == *std::ffi::OsStr::new("C"))
                .unwrap_or(false);
            let empty = std::ffi::CString::new("").expect("empty CString");
            let c_locale = std::ffi::CString::new("C").expect("\"C\" CString");
            unsafe {
                if !lc_all_is_c {
                    // Under NS, `ns_init_locale ()` runs first (emacs.c:1648-1651):
                    // it exports LANG from the system locale when none is inherited.
                    ns_locale::init_before_setlocale();
                    // `setlocale (LC_ALL, "")` — pick up the environment's locale.
                    libc::setlocale(libc::LC_ALL, empty.as_ptr());
                }
                // `fixup_locale ()`: the Emacs Lisp reader needs `LC_NUMERIC == "C"` so
                // numbers are read and printed with '.' as the decimal separator
                // regardless of the user's locale (emacs.c:3192-3199).
                libc::setlocale(libc::LC_NUMERIC, c_locale.as_ptr());
            }
        }

        std::cfg_select! {
            target_os = "macos" => {
                mod ns_locale {
                    use std::os::unix::ffi::OsStrExt as _;

                    use objc2::rc::autoreleasepool;
                    use objc2_foundation::NSLocale;

                    /// The locale GNU falls back to when the C library cannot use LANG
                    /// (`ns_init_locale`, `src/nsterm.m:590-596`).
                    const NS_DEFAULT_LANG: &str = "en_US.UTF-8";

                    /// What `LANG` becomes under NS, GNU `ns_init_locale`
                    /// (`src/nsterm.m:569-600`): an inherited LANG wins; otherwise
                    /// LANG is the system locale's identifier with `.UTF-8`. Whichever
                    /// was chosen is offered to the C library once, and one it cannot
                    /// use yields the default.
                    #[derive(Clone, Debug, PartialEq, Eq)]
                    enum LocaleLang {
                        Usable(String),
                        Fallback { rejected: String },
                    }

                    fn ns_locale_lang(
                        inherited_lang: Option<&str>,
                        system_locale: &str,
                        c_locale_usable: impl Fn(&str) -> bool,
                    ) -> LocaleLang {
                        let lang = match inherited_lang.filter(|lang| !lang.is_empty()) {
                            Some(inherited) => inherited.to_owned(),
                            None => format!("{system_locale}.UTF-8"),
                        };
                        if c_locale_usable(&lang) {
                            LocaleLang::Usable(lang)
                        } else {
                            LocaleLang::Fallback { rejected: lang }
                        }
                    }

                    /// GNU `ns_init_locale` (`src/nsterm.m:569-600`): macOS sets no
                    /// locale environment variables for an app launched from the GUI,
                    /// so LANG comes from `NSLocale`.
                    pub(super) fn init_before_setlocale() {
                        // GNU creates its outer autorelease pool before any
                        // Objective-C code (`ns_init_pool`, nsterm.m:560-565).
                        let system_locale = autoreleasepool(|_| {
                            NSLocale::currentLocale().localeIdentifier().to_string()
                        });
                        // `getenv ("LANG")` yields bytes. Ones that are not UTF-8
                        // cannot name a locale, so the C library rejects them below.
                        let inherited_lang = std::env::var_os("LANG")
                            .map(|lang| String::from_utf8_lossy(lang.as_bytes()).into_owned());
                        let lang =
                            match ns_locale_lang(inherited_lang.as_deref(), &system_locale, |lang| {
                                // GNU offers LANG to `setlocale` once to learn whether
                                // the C library can use it; `main` initializes the
                                // locale again after.
                                std::ffi::CString::new(lang).is_ok_and(|lang| unsafe {
                                    !libc::setlocale(libc::LC_ALL, lang.as_ptr()).is_null()
                                })
                            }) {
                                LocaleLang::Usable(lang) => lang,
                                LocaleLang::Fallback { rejected } => {
                                    eprintln!(
                                        "LANG={rejected} cannot be used, using {NS_DEFAULT_LANG} instead."
                                    );
                                    NS_DEFAULT_LANG.to_owned()
                                }
                            };
                        // SAFETY: this runs where the process is still single-threaded
                        // (`run` and a zygote child) and before anything can be spawned.
                        unsafe { std::env::set_var("LANG", lang) };
                    }

                    #[cfg(test)]
                    mod tests {
                        use super::{LocaleLang, NS_DEFAULT_LANG, ns_locale_lang};

                        #[test]
                        fn an_inherited_lang_wins_and_an_empty_one_counts_as_absent() {
                            assert_eq!(
                                ns_locale_lang(Some("de_DE.UTF-8"), "en_US", |_| true),
                                LocaleLang::Usable("de_DE.UTF-8".to_owned())
                            );
                            assert_eq!(
                                ns_locale_lang(Some(""), "fr_FR", |_| true),
                                LocaleLang::Usable("fr_FR.UTF-8".to_owned())
                            );
                        }

                        #[test]
                        fn the_system_locale_identifier_becomes_lang_with_utf8() {
                            assert_eq!(
                                ns_locale_lang(None, "zh_Hans_CN", |_| true),
                                LocaleLang::Usable("zh_Hans_CN.UTF-8".to_owned())
                            );
                        }

                        #[test]
                        fn a_lang_the_c_library_cannot_use_falls_back_to_the_gnu_default() {
                            assert_eq!(
                                ns_locale_lang(None, "xx_YY", |_| false),
                                LocaleLang::Fallback {
                                    rejected: "xx_YY.UTF-8".to_owned()
                                }
                            );
                            // The check applies to an inherited LANG too, as in GNU.
                            assert_eq!(
                                ns_locale_lang(Some("broken"), "en_US", |lang| lang != "broken"),
                                LocaleLang::Fallback {
                                    rejected: "broken".to_owned()
                                }
                            );
                            assert_eq!(NS_DEFAULT_LANG, "en_US.UTF-8");
                        }
                    }
                }
            }
            _ => {
                mod ns_locale {
                    pub(super) fn init_before_setlocale() {}
                }
            }
        }
    }
    _ => {
        pub(super) fn increase_stack_limit() {}

        pub(super) fn initialize_system_locale() {}
    }
}
