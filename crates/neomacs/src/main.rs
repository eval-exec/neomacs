//! Neomacs — standalone Rust binary
//!
//! Uses the neovm-core Elisp evaluator with a GNU Emacs-compatible command
//! loop.  The evaluator's `recursive_edit()` drives the main event loop:
//!
//!   read_char() → key-binding → command-execute → redisplay
//!
//! All editing commands, keybindings, and user customizations come from Elisp
//! (loaded .el files), just like GNU Emacs.  Only the core command loop and
//! low-level primitives are implemented in Rust.

// Several CLI/redisplay entry points here take many positional parameters;
// folding them into structs is a separate refactor, out of scope for the gate.
#![allow(clippy::too_many_arguments)]
use neovm_core::emacs_core::xfaces::realization::XfacesRealizationContextExt;
use neovm_core::foreign_bytes::ForeignBytes;
use neovm_core::window::display::WindowDisplayContextExt;

// Global allocator: TiKV jemalloc is the Linux production default; mimalloc
// remains the default elsewhere and is available for Linux throughput
// comparisons. `--no-default-features` with neither explicit allocator feature
// uses the system allocator. These affect Rust allocations, not linked C
// libraries.
// `cfg(not(test))`: `lib.rs` re-includes this file as `pub mod startup`, so a
// test target that links the neomacs lib would otherwise declare a SECOND
// `#[global_allocator]` and fail to compile ("conflicts with global allocator
// in: neomacs"). The product binary is never built with `cfg(test)`, so its
// allocator selection is untouched; test binaries use the system allocator.
#[cfg(not(test))]
cfg_select! {
    any(
        all(feature = "mimalloc", feature = "jemalloc"),
        all(feature = "platform-allocator", feature = "mimalloc"),
        all(feature = "platform-allocator", feature = "jemalloc"),
    ) => {
        compile_error!(
            "features `platform-allocator`, `mimalloc`, and `jemalloc` are mutually exclusive"
        );
    }
    feature = "platform-allocator" => {
        #[global_allocator]
        static GLOBAL: neomacs_allocator::PlatformAllocator =
            neomacs_allocator::PLATFORM_ALLOCATOR;
    }
    all(feature = "mimalloc", target_os = "linux") => {
        // mimalloc initializes its environment options from an ELF constructor
        // with priority 101. Install Neomacs' default immediately before that:
        // `set_default` changes the compiled fallback without marking the
        // option initialized, so MIMALLOC_ARENA_EAGER_COMMIT can still override
        // it when mimalloc processes the environment.
        unsafe extern "C" fn configure_mimalloc_before_process_init() {
            // mimalloc option 4 is `mi_option_arena_eager_commit`.
            unsafe { libmimalloc_sys::mi_option_set_default(4, 0) };
        }

        #[used]
        #[unsafe(link_section = ".init_array.00100")]
        static CONFIGURE_MIMALLOC: unsafe extern "C" fn() =
            configure_mimalloc_before_process_init;

        #[global_allocator]
        static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
    }
    feature = "mimalloc" => {
        #[global_allocator]
        static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
    }
    feature = "jemalloc" => {
        #[global_allocator]
        static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
    }
    _ => {}
}

cfg_select! {
    all(
        target_os = "linux",
        any(feature = "platform-allocator", feature = "jemalloc"),
    ) => {
        // jemalloc reads this symbol before main. Two arenas for the main and
        // render workloads; _RJEM_MALLOC_CONF still overrides these defaults.
        //
        // Decay is DEFERRED (jemalloc's stock 10s), not immediate: with
        // decay 0 the pdump-load/startup churn issued 157 madvise
        // (MADV_DONTNEED) calls discarding 20.6 MiB that startup promptly
        // re-touched — ~1.4K extra minor faults per launch (measured
        // 11,200 -> ~9,780 with purging deferred). Startup's transient peak
        // is bounded by the explicit one-shot purge in
        // `jemalloc_release_startup_slack` once the evaluator is up.
        //
        // Slabs are 16 pages for every small size class. At the stock sizes a
        // bignum loop's limb vectors (malachite's) emptied and refilled slabs
        // of a few regions each, and the slab turnover cost elb pidigits 12.7%
        // of its instructions (41.62G -> 36.35G, GNU 36.54G; other rows within
        // 0.3%, startup and peak RSS unchanged). 1025-4096 alone recovers
        // 8%, 8 pages 10%, 32 pages 14%.
        union JemallocConfigPointer {
            byte: &'static u8,
            c_char: &'static libc::c_char,
        }

        #[unsafe(export_name = "_rjem_malloc_conf")]
        pub static JEMALLOC_CONFIG: Option<&'static libc::c_char> = Some(unsafe {
            JemallocConfigPointer {
                byte: &b"dirty_decay_ms:10000,muzzy_decay_ms:10000,narenas:2,slab_sizes:1-4096:16\0"[0],
            }
            .c_char
        });
    }
    _ => {}
}

mod args;
mod build_info;
mod chrome_sync;
mod daemon;
pub(crate) mod frame_layout;
#[cfg(feature = "gc-memory-telemetry")]
mod gc_memory_allocator;
mod image_catalog;
mod input_bridge;
mod jit_hooks;
mod platform_host;
mod platform_startup;
mod process_restart;
mod render_loop_host;
mod video_host;
#[cfg(windows)]
mod windows_app_id;
mod zygote;
use chrome_sync::{
    note_redisplayed_linux_scroll_bars, note_redisplayed_linux_tool_bar,
    note_redisplayed_macos_tool_bar,
};
use input_bridge::publication::{InputPublisher, InputRoute, PrimaryInputPublisher};
use jit_hooks::{
    mark_jit_command_loop_entry, maybe_drain_aot_pgo, maybe_prepopulate_aot, maybe_report_jit_stats,
};
use neomacs_display_runtime::tty_input::Publication;
use neovm_core::window::DisplayFrameExt;
use neovm_core::window::DisplayFrameManagerExt;
use platform_host::PlatformHostState;
use platform_startup::{
    exit_cancelled_gui_startup, increase_stack_limit, initialize_system_locale,
    jemalloc_release_startup_slack,
};
use render_loop_host::RenderLoopHost;
#[cfg(all(test, feature = "video"))]
use video_host::ResolvedVideoRegistry;
use video_host::VideoHostState;
mod primary_tty;
mod secondary_tty;
mod startup_font;
mod startup_frame;
mod startup_resources;
mod termcap_input;
pub(crate) mod terminal_capabilities;
#[cfg(target_os = "linux")]
mod text_huge_pages;
pub(crate) mod tty_frontend;
pub(crate) mod tty_init;
pub(crate) mod tty_output;

#[cfg(feature = "neo-term")]
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionName, SelectionOfferData, SelectionOwner,
    SelectionReply, SelectionRequest, SelectionTarget, SelectionValue, VideoId, VisualConfig,
    WebViewId,
};

fn selection_reply_value(reply: SelectionReply) -> Option<SelectionValue> {
    match reply {
        SelectionReply::Data(value) => Some(value),
        SelectionReply::Absent(_) | SelectionReply::Targets(_) => None,
    }
}
use neomacs_display_runtime::render_thread::{
    RenderEventLoop, RenderEventLoopProxy, RenderLoopError, RenderLoopTerminals,
    SharedImageRenderState, SharedMonitorInfo, StartupInterrupt, run_render_loop_current_thread,
};
use neomacs_display_runtime::shader_surface::{
    SurfaceChannelSource as RendererChannelSource, SurfaceContract,
    SurfaceShaderLanguage as RendererShaderLanguage, SurfaceUniformInit, validate_surface_glsl,
    validate_surface_wgsl,
};
use neomacs_display_runtime::thread_comm::{
    AssetCommand, ClipboardCommand, ConfigCommand, EmacsComms, FrameRef, FrameShaderAvailability,
    FrameShaderExecution, FrameShaderRequestId, FrameStackingRequest,
    InputEvent as DisplayInputEvent, LifecycleCommand, RenderCommand, RenderComms,
    SharedRenderCapabilities, SurfaceSource, ThreadComms, UiCommand, WindowCommand,
    WindowFullscreenMode, WindowIconCommand,
};
#[cfg(feature = "neo-term")]
use neomacs_display_runtime::{terminal::SharedTerminals, thread_comm::TerminalCommand};
use neomacs_layout_engine::font::metrics::{FontMetricsService, SelectedFontInfo};
use neomacs_layout_engine::font::sizing::{
    FontSizing, FrameFontOpening, FrameFontScalePolicy, OpeningPx, ResolvedFrameFontScale,
    resolve_frame_font_scale,
};
use neomacs_layout_engine::font_backend::{DriverChosenOpen, QueryOpening};
use neomacs_layout_engine::gui_chrome::compact_bar_mode_enabled;
use neomacs_video_model::{PlaybackAction, VideoOpenRequest};
use neomacs_webview::{
    BrowsingRelationship, FindAction, HistoryAction, NavigationTarget, ScriptRequest,
    ScriptRequestId, ScriptWorld, StoragePartition, SyntheticKeyPress, WebContentSize,
    WebFindOptions, WebProfileId, WebViewCommand, WebViewCreate, WebViewModifiers, WebViewPolicy,
    ZoomDelta,
};
use neovm_core::emacs_core::eval::{GraphicalConnectionEstablisher, OpenedGraphicalConnection};

use neovm_core::buffer::{BufferId, EmacsBytePos, LispCharPos1};
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::display::gui_window_system_symbol;
use neovm_core::emacs_core::display_host::{
    AvailableFontFamilyName, FontCoverage, FontCoverageRequest, FontCoverageTarget,
    FontEntityHandle, FontGlyphMetricsRepr, FontGlyphMetricsRequest, FontResolveRequest,
    FrameFontRequest, XwidgetScriptRequestId,
};
#[cfg(feature = "neo-term")]
use neovm_core::emacs_core::display_host::{
    TerminalCreateRequest, TerminalFloatPlacement, TerminalGridSize, TerminalId,
};
use neovm_core::emacs_core::eval::TitleBarFile;
use neovm_core::emacs_core::eval::{
    FontEntityMetricsRequest, FontOtfCapability, FontSpecResolveRequest, FrameFontSelection,
    GuiFrameHostSize, ResolvedFontEntityMetrics, ResolvedFontMatch, ResolvedFontSpecMatch,
    ResolvedFrameFont, ResolvedOpenedFont, ResolvedSurface, ResolvedVideo, ResolvedWebKit,
    ShaderSurfaceContent, ShaderSurfaceCreateRequest, ShaderSurfaceLanguage,
    ShaderSurfaceUniformInit, SurfaceChannelKind, SurfaceResolveRequest, VideoResolveRequest,
    WebKitResolveRequest, WebKitResolveSource,
};
use neovm_core::emacs_core::image_catalog::{ImageCatalog, ImageResolveRequest, ImageSizeLimit};
use neovm_core::emacs_core::intern::intern;
use neovm_core::emacs_core::load::{
    BuildDetails, LoadupDumpInvocation, LoadupDumpMode, LoadupInvocation, RuntimeImageRole,
    TEMACS_ROLE_BINARY_NAME, command_line_argument_value, find_file_in_load_path, get_load_path,
    load_file,
};
#[cfg(test)]
use neovm_core::emacs_core::print::format_value_for_diagnostic;
use neovm_core::emacs_core::terminal::pure::{
    TerminalRuntimeConfig, configure_terminal_runtime, ensure_terminal_runtime_owner,
    reset_terminal_host, reset_terminal_runtime, set_initial_terminal_winsize_query,
    set_terminal_host,
};
use neovm_core::emacs_core::value::list_length;
use neovm_core::emacs_core::{
    Context, DisplayHost, FrameIconRequest, GraphicalFaceAttribute, GuiFrameHostRequest,
    MenuPresentation, PopupMenuRequest,
};
use neovm_core::face::{FaceHeight, FontWeight, LFaceAttr};
use neovm_core::heap_types::LispString;
use neovm_core::window::{
    FrameDisplayIdentity, FrameFullscreen, FrameId, FrameParam, FrameVisibility,
    GuiBarPresentation, Window,
};

use image_catalog::{AsyncImageCatalog, RedisplayWaker};

#[derive(Debug, Clone, PartialEq, Eq)]
// Variants share a `Print*` prefix by design (all are print-and-exit CLI
// actions); the naming lint is allowed here.
#[allow(clippy::enum_variant_names)]
enum EarlyCliAction {
    PrintHelp { program: String },
    PrintVersion,
    PrintFingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrontendKind {
    Gui,
    Tty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeMode {
    Raw,
    BootstrapUse,
    FinalRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpImageKind {
    Bootstrap,
    Final,
}

impl RuntimeMode {
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Raw => TEMACS_ROLE_BINARY_NAME,
            Self::BootstrapUse => "bootstrap-neomacs",
            Self::FinalRun => "neomacs",
        }
    }

    pub const fn dump_image_kind(self) -> Option<DumpImageKind> {
        match self {
            Self::Raw => None,
            Self::BootstrapUse => Some(DumpImageKind::Bootstrap),
            Self::FinalRun => Some(DumpImageKind::Final),
        }
    }
}

fn runtime_mode_from_program_name(program: impl AsRef<OsStr>) -> RuntimeMode {
    let program = program.as_ref();
    let file_name = Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy();
    let file_name = file_name.strip_suffix(".exe").unwrap_or(&file_name);
    match file_name {
        TEMACS_ROLE_BINARY_NAME => RuntimeMode::Raw,
        "bootstrap-neomacs" => RuntimeMode::BootstrapUse,
        _ => RuntimeMode::FinalRun,
    }
}

fn runtime_mode_from_argv<I, S>(args: I) -> RuntimeMode
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .next()
        .map(|arg| runtime_mode_from_program_name(arg))
        .unwrap_or(RuntimeMode::FinalRun)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupOptions {
    gui: startup_resources::GuiStartupOptions,
    rows_query_admission: neomacs_layout_engine::RowsQueryAdmission,
    frontend: FrontendKind,
    /// The arguments Lisp gets, with the bytes they had on the command line.
    forwarded_args: Vec<OsString>,
    /// Last explicit `-d` / `--display` / `-display` argument for GUI startup
    /// (GNU `emacs.c:2092-2120`), cleared when `frontend == FrontendKind::Tty`.
    explicit_display: Option<String>,
    terminal_device: Option<OsString>,
    noninteractive: bool,
    start_directory: platform_startup::StartDirectory,
    /// The current directory before `--chdir`, GNU's `original_pwd`.
    launch_directory: Option<PathBuf>,
    daemon: Option<daemon::Options>,
    temacs_mode: Option<LoadupDumpMode>,
    dump_file_override: Option<PathBuf>,
    /// Set by `-Q` (peek) and `-x` (consumed). Mirrors GNU
    /// `no_site_lisp` at emacs.c:2126/2135.
    no_site_lisp: bool,
    /// Set by `-nl` / `--no-loadup`. Mirrors GNU `no_loadup` at
    /// emacs.c:2031. Only meaningful in `RuntimeMode::Raw`, where it
    /// suppresses the `-l loadup` splice that would otherwise force
    /// `loadup.el` to run.
    no_loadup: bool,
    /// Set by `-no-build-details` / `--no-build-details`. Mirrors GNU
    /// `build_details` at emacs.c:2037 (where the negation is taken).
    /// When true, build-time strings (e.g. `emacs-build-time`) should
    /// be cleared rather than populated.
    no_build_details: bool,
}

/// Whether a run is interactive (a real terminal/GUI session) or batch
/// (`--batch`).  Carried in `BootstrapDisplayConfig` because `bootstrap_buffers`
/// runs before the obarray `noninteractive` value is seeded, so the obarray
/// slot still holds the stale pdump value at that point and cannot be trusted
/// to mark the initial frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interactivity {
    Interactive,
    Batch,
}

impl Interactivity {
    fn from_noninteractive(noninteractive: bool) -> Self {
        if noninteractive {
            Interactivity::Batch
        } else {
            Interactivity::Interactive
        }
    }

    fn is_batch(self) -> bool {
        matches!(self, Interactivity::Batch)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct BootstrapDisplayConfig {
    kind: BootstrapDisplayKind,
    color_cells: i64,
    background_mode: &'static str,
    interactivity: Interactivity,
    font_defaults: neomacs_display_runtime::font_defaults::GuiFontDefaults,
}

/// Display kind and its scale facts available before a native window exists.
///
/// GUI startup retains the opened connection identity and resolved logical font
/// rule. Device scale is absent until winit realizes each particular window.
#[derive(Debug, Clone, PartialEq)]
enum BootstrapDisplayKind {
    Gui {
        frame_font_scale: ResolvedFrameFontScale,
        identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    },
    Tty {
        font_sizing: FontSizing,
    },
}

impl BootstrapDisplayConfig {
    fn frontend(&self) -> FrontendKind {
        match &self.kind {
            BootstrapDisplayKind::Gui { .. } => FrontendKind::Gui,
            BootstrapDisplayKind::Tty { .. } => FrontendKind::Tty,
        }
    }

    fn font_sizing(&self) -> FontSizing {
        match &self.kind {
            BootstrapDisplayKind::Gui {
                frame_font_scale, ..
            } => frame_font_scale.font_sizing(),
            BootstrapDisplayKind::Tty { font_sizing } => *font_sizing,
        }
    }

    #[cfg(test)]
    fn frame_font_scale(&self) -> Option<ResolvedFrameFontScale> {
        match &self.kind {
            BootstrapDisplayKind::Gui {
                frame_font_scale, ..
            } => Some(*frame_font_scale),
            BootstrapDisplayKind::Tty { .. } => None,
        }
    }
}

/// Font scale and bootstrap config for a host the render thread already opened.
/// The event loop stays in that host until `run` takes it.
struct GuiConnectionSetup {
    display: BootstrapDisplayConfig,
    font_observer: neomacs_display_runtime::font_defaults::FontDefaultsObserver,
}

/// Hostname for a graphical connection. Batch and TTY startup never call this.
fn graphical_system_name() -> String {
    hostname::get()
        .map(|name| name.to_string_lossy().replace([' ', '\t'], "-"))
        .unwrap_or_else(|_| "localhost".into())
}

fn finish_gui_connection(
    interactivity: Interactivity,
    host: &neomacs_display_runtime::render_thread::NativeGuiHost,
) -> Result<GuiConnectionSetup, String> {
    let identity = host.identity().clone();
    let font_observer =
        neomacs_display_runtime::font_defaults::observe_font_defaults(identity.backend())
            .map_err(|error| format!("failed to observe desktop fonts: {error}"))?;
    platform_startup::observe_gui_connection_platform_defaults(&identity, &font_observer);
    // Native Wayland consumes logical text DPI from the same settings owner
    // that discovered the desktop fonts. Backing scale remains frame-local.
    let observation = match (host.observation(), font_observer.initial_text_dpi()) {
        (neomacs_display_protocol::DisplayObservation::Wayland, Some(dpi)) => {
            neomacs_display_protocol::DisplayObservation::WaylandWithTextDpi(dpi)
        }
        (observation, _) => observation,
    };
    let mut display = bootstrap_gui_display_config(
        interactivity,
        gui_frame_font_scale_from_observation(observation),
        identity,
    );
    display.font_defaults = font_observer.initial().clone();
    Ok(GuiConnectionSetup {
        display,
        font_observer,
    })
}

const EARLY_HELP_BODY: &str = concat!(
    "Run Neomacs, the extensible, customizable, self-documenting real-time\n",
    "display editor.  The recommended way to start Neomacs for normal editing\n",
    "is with no options at all.\n",
    "\n",
    "Run M-x info RET m emacs RET m emacs invocation RET inside Emacs to\n",
    "read the main documentation for these command-line arguments.\n",
    "\n",
    "Initialization options:\n",
    "\n",
    "--batch                     do not do interactive display; implies -q\n",
    "--chdir DIR                 change to directory DIR\n",
    "--daemon, --bg-daemon[=NAME] start a (named) server in the background\n",
    "--fg-daemon[=NAME]          start a (named) server in the foreground\n",
    "--debug-init                enable Emacs Lisp debugger for init file\n",
    "--display, -d DISPLAY       use X server DISPLAY\n",
    "--no-build-details          do not add build details such as time stamps\n",
    "--no-desktop                do not load a saved desktop\n",
    "--no-init-file, -q          load neither ~/.emacs nor default.el\n",
    "--no-loadup, -nl            do not load loadup.el into bare Emacs\n",
    "--no-site-file              do not load site-start.el\n",
    "--no-x-resources            do not load X resources\n",
    "--no-site-lisp, -nsl        do not add site-lisp directories to load-path\n",
    "--no-splash                 do not display a splash screen on startup\n",
    "--no-window-system, -nw     do not communicate with X, ignoring $DISPLAY\n",
    "--init-directory=DIR        use DIR when looking for the Emacs init files.\n",
    "--rows-query-admission=MODE  TTY Rows reuse: exact-proven (default) or off\n",
    "--quick, -Q                 equivalent to:\n",
    "                              -q --no-site-file --no-site-lisp --no-splash\n",
    "                              --no-x-resources\n",
    "--script FILE               run FILE as an Emacs Lisp script\n",
    "-x                          to be used in #!/usr/bin/emacs -x\n",
    "                              and has approximately the same meaning\n",
    "                              as -Q --script\n",
    "--terminal, -t DEVICE       use DEVICE for terminal I/O\n",
    "--user, -u USER             load ~USER/.emacs instead of your own\n",
    "\n",
    "Action options:\n",
    "\n",
    "FILE                    visit FILE\n",
    "+LINE                   go to line LINE in next FILE\n",
    "+LINE:COLUMN            go to line LINE, column COLUMN, in next FILE\n",
    "--directory, -L DIR     prepend DIR to load-path (with :DIR, append DIR)\n",
    "--eval EXPR             evaluate Emacs Lisp expression EXPR\n",
    "--execute EXPR          evaluate Emacs Lisp expression EXPR\n",
    "--file FILE             visit FILE\n",
    "--find-file FILE        visit FILE\n",
    "--funcall, -f FUNC      call Emacs Lisp function FUNC with no arguments\n",
    "--insert FILE           insert contents of FILE into current buffer\n",
    "--kill                  exit without asking for confirmation\n",
    "--load, -l FILE         load Emacs Lisp FILE using the load function\n",
    "--visit FILE            visit FILE\n",
    "\n",
    "Display options:\n",
    "\n",
    "--background-color, -bg COLOR   window background color\n",
    "--basic-display, -D             disable many display features;\n",
    "                                  used for debugging Emacs\n",
    "--border-color, -bd COLOR       main border color\n",
    "--border-width, -bw WIDTH       width of main border\n",
    "--cursor-color, -cr COLOR       color of the Emacs cursor indicating point\n",
    "--font, -fn FONT                default font; must be fixed-width\n",
    "--foreground-color, -fg COLOR   window foreground color\n",
    "--fullheight, -fh               make the first frame high as the screen\n",
    "--fullscreen, -fs               make the first frame fullscreen\n",
    "--fullwidth, -fw                make the first frame wide as the screen\n",
    "--maximized, -mm                make the first frame maximized\n",
    "--geometry, -g GEOMETRY         window geometry\n",
    "--iconic                        start Neomacs in iconified state\n",
    "--internal-border, -ib WIDTH    width between text and main border\n",
    "--line-spacing, -lsp PIXELS     additional space to put between lines\n",
    "--mouse-color, -ms COLOR        mouse cursor color in Neomacs window\n",
    "--name NAME                     title for initial Neomacs frame\n",
    "--no-blinking-cursor, -nbc      disable blinking cursor\n",
    "--reverse-video, -r, -rv        switch foreground and background\n",
    "--title, -T TITLE               title for initial Neomacs frame\n",
    "--vertical-scroll-bars, -vb     enable vertical scroll bars\n",
    "--xrm XRESOURCES                set additional X resources\n",
    "--parent-id XID                 set parent window\n",
    "--help                          display this help and exit\n",
    "--fingerprint                   output fingerprint and exit\n",
    "--version                       output version information and exit\n",
    "\n",
    "You can generally also specify long option names with a single -; for\n",
    "example, -batch as well as --batch.  You can use any unambiguous\n",
    "abbreviation for a --option.\n",
    "\n",
    "Various environment variables and window system resources also affect\n",
    "the operation of Neomacs.  See the main documentation.\n",
    "\n",
    "Report bugs to https://github.com/eval-exec/neomacs-windows/issues.\n",
);

const BOOTSTRAP_CORE_FEATURES: &[&str] = &[];

fn classify_early_cli_action(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Option<EarlyCliAction> {
    let mut args = args.into_iter().map(Into::into);
    let program = args.next().unwrap_or_else(|| OsString::from("neomacs"));
    for arg in args {
        if arg == "--" {
            break;
        }
        match arg.to_str() {
            Some("--help" | "-help") => {
                return Some(EarlyCliAction::PrintHelp {
                    program: program.to_string_lossy().into_owned(),
                });
            }
            Some("--version" | "-version") => {
                return Some(EarlyCliAction::PrintVersion);
            }
            Some("--fingerprint" | "-fingerprint") => {
                return Some(EarlyCliAction::PrintFingerprint);
            }
            _ => {}
        }
    }
    None
}

fn render_help_text(program: &str) -> String {
    let mut out = String::new();
    let _ = write!(&mut out, "Usage: {program} [OPTION-OR-FILENAME]...\n\n");
    out.push_str(EARLY_HELP_BODY);
    out
}

fn render_version_text() -> String {
    let mut version = format!("Neomacs {}\n", neomacs_display_runtime::VERSION);
    build_info::write_build_provenance(&mut version);
    version.push_str("Standalone Rust binary for Neomacs (no C dependency)\n");
    version
}

fn render_fingerprint_text() -> String {
    format!("{}\n", neovm_core::emacs_core::pdump::fingerprint_hex())
}

fn render_startup_image_error(err: &neovm_core::emacs_core::error::EvalError) -> String {
    match err {
        neovm_core::emacs_core::error::EvalError::Signal {
            raw_data: Some(payload),
            ..
        } => payload
            .as_bare_symbol_name()
            .map(str::to_owned)
            .or_else(|| payload.as_utf8_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{err:?}")),
        _ => format!("{err:?}"),
    }
}

fn parse_startup_options(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Result<StartupOptions, String> {
    parse_startup_options_with_launch_dir(args, std::env::current_dir().ok())
}

fn parse_startup_options_with_launch_dir(
    args: impl IntoIterator<Item = impl Into<OsString>>,
    launch_directory: Option<PathBuf>,
) -> Result<StartupOptions, String> {
    use args::{ArgMatch, argmatch, sort_args};

    // GNU `argmatch` works on a `(argc, argv)` pair plus a `*skipptr`
    // index that mirrors the consumed cursor in argv. We model the same
    // shape: `parsed[0]` is the program name (matching argv[0]) and
    // `parsed[1..]` are the user-supplied tokens. The `idx` cursor below
    // is `*skipptr` — `argmatch` looks at `parsed[idx + 1]` so an idx of
    // 0 means "look at the first user token".
    let mut parsed: Vec<OsString> = args.into_iter().map(Into::into).collect();

    // GNU emacs.c:1502 — sort_args runs before the main matching
    // pass so the parser walks argv in canonical priority order. This
    // also has the effect of moving option/value pairs in front of
    // file-name args, matching how lisp/startup.el's `command-line` and
    // `command-line-1` expect to see them regardless of how the user
    // typed them on the command line.
    sort_args(&mut parsed)?;

    let program = parsed
        .first()
        .cloned()
        .unwrap_or_else(|| OsString::from("neomacs"));
    let mut forwarded_args = vec![program];
    let mut frontend = FrontendKind::Gui;
    let mut explicit_display = None;
    let mut terminal_device = None;
    let mut noninteractive = false;
    let mut start_directory = platform_startup::StartDirectory::PlatformDefault;
    let mut script_rewritten = false;
    let mut daemon = None;
    let mut temacs_mode = None;
    let mut dump_file_override = None;
    let mut no_site_lisp = false;
    let mut no_loadup = false;
    let mut no_build_details = false;
    let mut rows_query_admission = neomacs_layout_engine::RowsQueryAdmission::default();
    let mut gui = startup_resources::GuiStartupOptions::default();
    let mut idx = 0usize;

    while idx + 1 < parsed.len() {
        // GNU walks argv left-to-right inside `main()` after `sort_args`
        // has reordered things. Keep this array fixed while idx is live.
        // Each `argmatch` call looks at
        // `parsed[idx + 1]`; on a match it advances `idx` past the
        // consumed entry/entries. On no-match we drop to the catch-all
        // forwarding branch and bump `idx` ourselves.
        let next = parsed[idx + 1].as_os_str();

        // `--` is the terminator: every following token is forwarded
        // verbatim and parsing stops here.
        if next == "--" {
            forwarded_args.extend(parsed[idx + 1..].iter().cloned());
            break;
        }

        // Native engine policy, consumed before Lisp startup. The sorter keeps
        // value-taking options and their operands together, including --eval.
        match argmatch(
            &parsed,
            &mut idx,
            "-rows-query-admission",
            Some("--rows-query-admission"),
            "--rows-query-admission".len(),
            true,
        ) {
            ArgMatch::Value(value) => {
                rows_query_admission = value
                    .to_str()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| {
                        format!(
                            "neomacs: invalid --rows-query-admission value `{}`",
                            value.display()
                        )
                    })?;
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: --rows-query-admission requires an argument".to_owned());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        if let Some(options) = daemon::parse_option(next) {
            daemon = Some(options);
            frontend = FrontendKind::Tty;
            idx += 1;
            continue;
        }

        // -chdir / --chdir DIR (GNU emacs.c:1538-1561). Must run before
        // any later parsing or file resolution: GNU calls chdir() at
        // line 1549, so subsequent file-name args see the new cwd.
        match argmatch(&parsed, &mut idx, "-chdir", Some("--chdir"), 4, true) {
            ArgMatch::Value(dir) => {
                if let Err(e) = std::env::set_current_dir(&dir) {
                    return Err(format!("neomacs: Can't chdir to {}: {e}", dir.display()));
                }
                start_directory = platform_startup::StartDirectory::Inherited;
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-chdir' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // -nw / --no-window-system / --no-windows
        // (GNU emacs.c:1696-1697; the -nw row in standard_args[] declares
        // both long aliases with minlen 6.)
        match argmatch(
            &parsed,
            &mut idx,
            "-nw",
            Some("--no-window-system"),
            6,
            false,
        ) {
            ArgMatch::Bare => {
                start_directory = platform_startup::StartDirectory::Inherited;
                frontend = FrontendKind::Tty;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }
        match argmatch(&parsed, &mut idx, "-nw", Some("--no-windows"), 6, false) {
            ArgMatch::Bare => {
                start_directory = platform_startup::StartDirectory::Inherited;
                frontend = FrontendKind::Tty;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -batch / --batch (GNU emacs.c:1702)
        match argmatch(&parsed, &mut idx, "-batch", Some("--batch"), 5, false) {
            ArgMatch::Bare => {
                noninteractive = true;
                frontend = FrontendKind::Tty;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -script FILE / --script FILE (GNU emacs.c:1708-1717). GNU
        // sets noninteractive, then rewrites the matched argv slot to
        // -scriptload (an internal flag picked up later by
        // lisp/startup.el's command-line-1) before re-sorting. We do
        // the same: noninteractive + push -scriptload FILE into the
        // forwarded args. Lisp's command-line-1 in startup.el:2841 will
        // pick it up and load FILE.
        match argmatch(&parsed, &mut idx, "-script", Some("--script"), 3, true) {
            ArgMatch::Value(script_file) => {
                noninteractive = true;
                frontend = FrontendKind::Tty;
                forwarded_args.push(OsString::from("-scriptload"));
                forwarded_args.push(script_file);
                script_rewritten = true;
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-script' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // -x (GNU emacs.c:2132-2140). The `-x` form of shebang scripts:
        //   #!/usr/bin/neomacs -x
        // GNU sets noninteractive AND no_site_lisp, then rewrites argv
        // by replacing `-x` with the internal `-scripteval` flag.
        // lisp/startup.el:2841 picks up `-scripteval` and runs the
        // following file as evaluated text rather than loaded code.
        match argmatch(&parsed, &mut idx, "-x", None, 1, false) {
            ArgMatch::Bare => {
                noninteractive = true;
                frontend = FrontendKind::Tty;
                no_site_lisp = true;
                forwarded_args.push(OsString::from("-scripteval"));
                script_rewritten = true;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -nl / --no-loadup (GNU emacs.c:2031-2032). Skip loading
        // loadup.el under RuntimeMode::Raw. Consumed entirely; no
        // forwarding.
        match argmatch(&parsed, &mut idx, "-nl", Some("--no-loadup"), 6, false) {
            ArgMatch::Bare => {
                no_loadup = true;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -nsl / --no-site-lisp (GNU emacs.c:2034-2035). Drops site-lisp
        // directories from load-path before lread.c builds it.
        // Consumed entirely; no forwarding.
        match argmatch(&parsed, &mut idx, "-nsl", Some("--no-site-lisp"), 11, false) {
            ArgMatch::Bare => {
                no_site_lisp = true;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -no-build-details / --no-build-details (GNU emacs.c:2037-2038).
        // Inverts the GNU `build_details` global; when set, build-time
        // strings (e.g. `emacs-build-time`) should be cleared.
        // Consumed entirely; no forwarding.
        match argmatch(
            &parsed,
            &mut idx,
            "-no-build-details",
            Some("--no-build-details"),
            7,
            false,
        ) {
            ArgMatch::Bare => {
                no_build_details = true;
                continue;
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Value(_) | ArgMatch::MissingValue => unreachable!(),
        }

        // -temacs / --temacs (GNU emacs.c:1364). Forward the original
        // token(s) verbatim so any later consumer (Lisp or another
        // raw_loadup pass) sees the same shape GNU does — emacs.c
        // does NOT rewrite this slot, only the display slot.
        let pre_idx = idx;
        match argmatch(&parsed, &mut idx, "-temacs", Some("--temacs"), 8, true) {
            ArgMatch::Value(value) => {
                temacs_mode = Some(parse_temacs_mode(&value)?);
                for slot in &parsed[pre_idx + 1..=idx] {
                    forwarded_args.push(slot.clone());
                }
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-temacs' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // -dump-file / --dump-file (GNU emacs.c:942, 991). Same forward-
        // verbatim treatment as --temacs.
        let pre_idx = idx;
        match argmatch(
            &parsed,
            &mut idx,
            "-dump-file",
            Some("--dump-file"),
            6,
            true,
        ) {
            ArgMatch::Value(value) => {
                dump_file_override = Some(PathBuf::from(&value));
                for slot in &parsed[pre_idx + 1..=idx] {
                    forwarded_args.push(slot.clone());
                }
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-dump-file' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // -t / --terminal (GNU emacs.c:1665)
        match argmatch(&parsed, &mut idx, "-t", Some("--terminal"), 4, true) {
            ArgMatch::Value(device) => {
                frontend = FrontendKind::Tty;
                start_directory = platform_startup::StartDirectory::Inherited;
                terminal_device = Some(device);
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-t' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // -d / --display / -display (GNU emacs.c:2092-2120 — last one wins).
        // Record the value for native GUI startup (selecting X11 vs Wayland
        // and applying the target display before winit opens) and re-forward
        // it so Lisp's `command-line-1` / `x-handle-display` observes it where
        // GNU does.
        match argmatch(&parsed, &mut idx, "-d", Some("--display"), 3, true) {
            ArgMatch::Value(value) => {
                explicit_display = Some(value.to_string_lossy().into_owned());
                forwarded_args.push(OsString::from("-d"));
                forwarded_args.push(value);
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-d' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }
        // -display alone (no long form) — GNU emacs.c:2099 has lstr = 0
        // for this row. Use a None lstr to match.
        match argmatch(&parsed, &mut idx, "-display", None, 0, true) {
            ArgMatch::Value(value) => {
                explicit_display = Some(value.to_string_lossy().into_owned());
                forwarded_args.push(OsString::from("-display"));
                forwarded_args.push(value);
                continue;
            }
            ArgMatch::MissingValue => {
                return Err("neomacs: option `-display' requires an argument".to_string());
            }
            ArgMatch::NoMatch => {}
            ArgMatch::Bare => unreachable!(),
        }

        // Retain GUI preparation options without consuming Lisp's arguments.
        // Reuse the sorter's classification so an operand such as "--font"
        // belonging to --eval cannot become a second option here.
        if let Some(matched) = args::classify_standard_arg(&parsed[idx + 1]) {
            let (_, inline) = args::split_inline_value(&parsed[idx + 1]);
            if matched.option.nargs != 0 || inline.is_none() {
                let value =
                    inline.or_else(|| (matched.operands != 0).then(|| parsed[idx + 2].as_os_str()));
                let value = value.map(OsStr::to_string_lossy);
                gui.observe(matched.option.name, value.as_deref());
            }
            forwarded_args.extend_from_slice(&parsed[idx + 1..idx + 2 + matched.operands]);
            idx += 1 + matched.operands;
            continue;
        }
        // No standard option matched at this position: forward verbatim.
        forwarded_args.push(parsed[idx + 1].clone());
        idx += 1;
    }

    // GNU re-sorts after --script/-x become lower-priority Lisp actions
    // (emacs.c:1711-1716,2137-2139). Restore that order once native matching
    // is finished, while the forwarded option/operand pairs are still intact.
    if script_rewritten {
        sort_args(&mut forwarded_args)?;
    }

    if daemon.is_some() {
        frontend = FrontendKind::Tty;
    }
    if noninteractive {
        start_directory = platform_startup::StartDirectory::Inherited;
    }
    if frontend == FrontendKind::Tty {
        explicit_display = None;
        // A TTY/batch session never opens the X display: GNU -batch/-nw do
        // not, and native display observation belongs to the GUI runtime.
        let mut tty_args = Vec::with_capacity(forwarded_args.len());
        if let Some(program) = forwarded_args.first() {
            tty_args.push(program.clone());
        }
        let mut arg_iter = forwarded_args.iter().skip(1);
        while let Some(arg) = arg_iter.next() {
            let (name, inline) = args::split_inline_value(arg);
            match (name.to_str(), inline) {
                (Some("-d" | "-display" | "--display" | "--terminal" | "-t"), None) => {
                    let _ = arg_iter.next();
                    continue;
                }
                (Some("--display" | "--terminal"), Some(_)) => continue,
                _ => {}
            }
            tty_args.push(arg.clone());
        }
        forwarded_args = tty_args;
    }

    // -Q / --quick / -quick PEEK (GNU emacs.c:2123-2130). GNU walks
    // argv one more time looking for any of these three spellings; if
    // found, it sets `no_site_lisp = 1` and leaves the flag in argv so
    // lisp/startup.el (`command-line` at lisp/startup.el:1404) can also
    // act on it. Critically the flag is NOT consumed — only `no_site_lisp`
    // is updated as a side effect. This is the only "peek but do not
    // consume" idiom in GNU's parser.
    //
    // We replicate the same scan over `forwarded_args` (the survivors
    // of the consume pass) since that's what the rest of startup will
    // see. Skip if `no_site_lisp` is already set (e.g. by an earlier
    // -nsl or -x), matching GNU's `if (! no_site_lisp)` guard.
    if !no_site_lisp
        && forwarded_args
            .iter()
            .skip(1)
            .any(|a| a == "-Q" || a == "--quick" || a == "-quick")
    {
        no_site_lisp = true;
    }

    Ok(StartupOptions {
        gui,
        rows_query_admission,
        frontend,
        forwarded_args,
        explicit_display,
        terminal_device,
        noninteractive,
        start_directory,
        launch_directory,
        daemon,
        temacs_mode,
        dump_file_override,
        no_site_lisp,
        no_loadup,
        no_build_details,
    })
}

fn parse_temacs_mode(value: &OsStr) -> Result<LoadupDumpMode, String> {
    match value.to_str() {
        Some("pbootstrap") => Ok(LoadupDumpMode::Pbootstrap),
        Some("pdump") => Ok(LoadupDumpMode::Pdump),
        _ => Err(format!(
            "neomacs: invalid --temacs mode `{}`",
            value.display()
        )),
    }
}

fn bootstrap_tty_display_config(interactivity: Interactivity) -> BootstrapDisplayConfig {
    BootstrapDisplayConfig {
        kind: BootstrapDisplayKind::Tty {
            font_sizing: FontSizing::gnu_x11_fallback(),
        },
        color_cells: tty_init::detect_tty_color_cells(),
        background_mode: tty_init::detect_tty_background_mode(),
        interactivity,
        font_defaults: neomacs_display_runtime::font_defaults::GuiFontDefaults::Portable,
    }
}

fn bootstrap_gui_display_config(
    interactivity: Interactivity,
    frame_font_scale: ResolvedFrameFontScale,
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
) -> BootstrapDisplayConfig {
    let font_defaults =
        neomacs_display_runtime::font_defaults::GuiFontDefaults::for_backend(identity.backend());
    BootstrapDisplayConfig {
        kind: BootstrapDisplayKind::Gui {
            frame_font_scale,
            identity,
        },
        color_cells: 16777216,
        // GNU `frame--current-background-mode` defaults GUI frames to
        // `light` unless a real background color or terminal default says
        // otherwise. Live frame-parameter updates recompute this later.
        background_mode: "light",
        interactivity,
        font_defaults,
    }
}

impl BootstrapDisplayConfig {
    fn window_system_symbol(&self) -> Option<&'static str> {
        match self.frontend() {
            // A GUI session whose native backend is X11 presents its frames and
            // terminals as `x`, so X-only packages (notably EXWM) can drive the
            // real display.  Other GUI backends stay `neo`.
            FrontendKind::Gui => Some(match &self.kind {
                BootstrapDisplayKind::Gui { identity, .. }
                    if identity.backend() == neomacs_display_protocol::GraphicalBackend::X11 =>
                {
                    "x"
                }
                _ => gui_window_system_symbol(),
            }),
            FrontendKind::Tty => None,
        }
    }

    fn display_type_symbol(&self) -> &'static str {
        if self.color_cells > 0 {
            "color"
        } else {
            "mono"
        }
    }
}

/// Authoritative initial window sizing for GUI frames, always routing
/// through the graphical connection's `GraphicalDisplayIdentity` so the
/// requested width agrees with `frame_config_scroll_bar_width`.
fn startup_dimensions_for_gui(
    frame_metrics: BootstrapFrameMetrics,
    display: &neomacs_display_protocol::GraphicalDisplayIdentity,
) -> (u32, u32) {
    let scroll_bar_width_px = display
        .default_scroll_bar_width_px()
        .unwrap_or(neovm_core::window::GUI_SCROLL_BAR_DEFAULT_WIDTH_PX);
    // GNU gui_figure_window_size (frame.c) seeds the first GUI frame from
    // an 80x36 text grid, then adds the scroll bar, fringes, menu bar and
    // tool bar *outside* that text area. The window we request here is later
    // divided into chrome + text, so we must reserve BOTH the side and top
    // chrome up front — otherwise the scroll bar/fringes eat into the columns
    // (frame 78 wide) and the menu/tool bars eat into the lines (frame 33).
    //
    // The text grid is 36 lines, minibuffer included: frame.c
    // gui_figure_window_size seeds `text_height = 36 * FRAME_LINE_HEIGHT`,
    // and FRAME_TEXT_HEIGHT covers the root and minibuffer windows. The
    // pinned 31.1 oracle under the GUI test harness reports
    // frame-text-height 612 at a 17 px line (root 595 + minibuffer 17)
    // and frame-height 36, on X11. An earlier 35 here matched a 31.0.90
    // run on a live desktop, whose window manager can trim the frame.
    let cols = 80u32;
    let text_rows = 36u32;
    // Side chrome the layout reserves outside the text columns: the
    // default vertical scroll bar plus the two 8px fringes plus the two
    // internal borders. GNU's gui_figure_window_size adds
    // FRAME_SCROLL_BAR_AREA_WIDTH, the toolkit default (16 px on GTK3,
    // `[NSScroller scrollerWidthForControlSize:scrollerStyle:]` on Cocoa),
    // not a character cell; sharing the display's default keeps the
    // requested window and the text area the layout reserves in agreement.
    const DEFAULT_FRINGE_PX: f32 = 8.0;
    let border = 2.0 * neovm_core::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH as f32;
    let side_chrome = scroll_bar_width_px as f32 + 2.0 * DEFAULT_FRINGE_PX + border;
    // Top chrome reserved above the text lines for a default GUI frame.
    // On macOS, the menu bar lives in the global screen menu bar
    // (`[NSApp setMainMenu:]`) and the tool bar lives in the window's external
    // `NSToolbar` (GNU Emacs 31.1 `src/nsfns.m:599-623, 723-771, 3604-3607`),
    // so neither reserves client-view height inside the initial frame; only
    // the top/bottom internal borders do. Elsewhere, reserve a one-line menu
    // bar (`char_height`) plus the icon-height tool bar plus the top/bottom
    // internal borders. Both bars default on under `-Q`; if a user disables
    // either this slightly over-reserves — the same default-configuration
    // assumption the side chrome makes for the scroll bar. The tool-bar height
    // mirrors GNU's image + margin + relief model
    // (`window::default_gui_tool_bar_line_height`).
    let top_chrome = border
        + platform_startup::extra_top_chrome_px(
            frame_metrics.char_height,
            frame_metrics.font_pixel_size,
        );
    let width = (cols as f32 * frame_metrics.char_width + side_chrome).round() as u32;
    let height = (text_rows as f32 * frame_metrics.char_height + top_chrome).round() as u32;
    (width.max(200), height.max(100))
}

fn startup_dimensions_for_tty(noninteractive: bool, daemon: bool) -> (u32, u32) {
    // GNU `make_frame` seeds the initial non-window frame with total
    // size 80x25. A daemon never reaches `init_tty`
    // (`dispnew.c:7222-7237`), so it uses that seed too.
    if !tty_init::initial_tty_fatal_checks_apply(noninteractive, daemon) {
        return (80, 25);
    }
    // TTY frames use 1x1 character cells (GNU Emacs frame.c:1184-1185),
    // so frame dimensions are in character cells, not pixels.
    // GNU `init_tty` (term.c:4805-4814) replaces an ioctl side `<= 0`
    // with termcap `co`/`li`, and `vfatal`s below 3×3. The initial
    // terminal is the fatal call (dispnew.c:7348). `make-terminal-frame`
    // does not use this size. The same call opens `/dev/tty` first
    // and fatals if that open fails (term.c:4464-4470).
    if let Some(diagnostic) = tty_init::initial_tty_open_failure() {
        eprintln!("emacs: {diagnostic}");
        std::process::exit(1);
    }
    match tty_init::initial_tty_startup_cells() {
        Ok(cells) => cells,
        Err(error) => {
            eprintln!("emacs: {error}");
            std::process::exit(1);
        }
    }
}

enum FrontendHandle {
    /// Single-thread TTY path: input reader only, rendering via TtyRif on eval thread.
    TtyRifInput(tty_frontend::TtyInputReader),
    Batch,
}

/// Startup retains the auxiliary-terminal owner until late input activation.
/// The primary publisher has already moved into its selected native owner.
enum TtyInputConnection {
    Noninteractive,
    Interactive {
        secondary_factory: secondary_tty::SecondaryTtyFactory,
    },
}

impl std::fmt::Debug for TtyInputConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Noninteractive => f.write_str("TtyInputConnection::Noninteractive"),
            Self::Interactive { .. } => f
                .debug_struct("TtyInputConnection::Interactive")
                .finish_non_exhaustive(),
        }
    }
}

impl FrontendHandle {
    fn join(self) {
        match self {
            Self::TtyRifInput(handle) => handle.join(),
            Self::Batch => {}
        }
    }
}

#[derive(Clone)]
enum GuiEventLoopWaker {
    Proxy(RenderEventLoopProxy),
    #[cfg(test)]
    TestCallback(Arc<dyn Fn() + Send + Sync>),
}

impl GuiEventLoopWaker {
    fn new(proxy: RenderEventLoopProxy) -> Self {
        Self::Proxy(proxy)
    }

    #[cfg(test)]
    fn from_test_callback(callback: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::TestCallback(callback)
    }

    fn wake(&self) {
        match self {
            Self::Proxy(proxy) => proxy.wake_up(),
            #[cfg(test)]
            Self::TestCallback(callback) => callback(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EvaluatorExit {
    exit_code: i32,
    restart: bool,
}

impl EvaluatorExit {
    const OK: Self = Self {
        exit_code: 0,
        restart: false,
    };
}

const GUI_EVALUATOR_THREAD_STACK_SIZE: usize = 64 * 1024 * 1024;
const CLIPBOARD_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// FIFO cap for the declarative-surface memo: each resolved entry keeps a
/// live GPU texture on the render thread, so the memo must not grow without
/// bound.
const RESOLVED_SURFACE_MEMO_CAP: usize = 64;

/// Memo for declarative `(surface :shader …)` display specs, FIFO-bounded at
/// [`RESOLVED_SURFACE_MEMO_CAP`] entries.
///
/// Inserting past the cap evicts the oldest entry and reports its surface id
/// so the caller can queue `AssetCommand::SurfaceFree` for the GPU objects.
/// Evicting a spec that is still displayed is safe: the resolver re-runs on
/// every redisplay walk of a visible spec, so an evicted-but-visible spec
/// simply re-creates its surface on the next walk — eviction costs a
/// re-resolve, never correctness.
#[derive(Default)]
struct ResolvedSurfaceMemo {
    entries: HashMap<SurfaceResolveRequest, Option<ResolvedSurface>>,
    /// Insertion order of `entries` keys, oldest first.
    order: VecDeque<SurfaceResolveRequest>,
}

impl ResolvedSurfaceMemo {
    fn get(&self, request: &SurfaceResolveRequest) -> Option<Option<ResolvedSurface>> {
        self.entries.get(request).cloned()
    }

    /// Insert a resolution, evicting the oldest entry once the cap is
    /// reached. Returns the surface id of an evicted *resolved* entry so the
    /// caller can free its GPU objects (failed resolutions memoize `None`
    /// and have nothing to free).
    fn insert(
        &mut self,
        request: SurfaceResolveRequest,
        resolved: Option<ResolvedSurface>,
    ) -> Option<u32> {
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            self.entries.entry(request.clone())
        {
            // Re-resolution of a known spec: refresh the value in place and
            // keep the FIFO position so `order` never holds duplicate keys.
            entry.insert(resolved);
            return None;
        }
        let evicted = if self.entries.len() >= RESOLVED_SURFACE_MEMO_CAP {
            self.order.pop_front().and_then(|oldest| {
                self.entries
                    .remove(&oldest)
                    .flatten()
                    .map(|old| old.surface_id)
            })
        } else {
            None
        };
        self.order.push_back(request.clone());
        self.entries.insert(request, resolved);
        evicted
    }
}

fn font_entity_query(
    request: &FontSpecResolveRequest,
) -> neomacs_layout_engine::font::resolver::FontEntityQuery {
    let family = request
        .family
        .as_ref()
        .and_then(LispString::as_utf8_str)
        .and_then(neomacs_layout_engine::font_backend::FontFamilyName::new);
    let mut query = neomacs_layout_engine::font::resolver::FontEntityQuery::new(family)
        .with_selection(request.selection);
    if let Some(driver) = request.driver {
        query = query.with_driver(driver);
    }
    if let Some(foundry) = request.foundry.as_ref().and_then(LispString::as_utf8_str) {
        query = query.with_foundry(foundry);
    }
    if let Some(registry) = request.registry.as_ref().and_then(LispString::as_utf8_str) {
        query = query.with_registry(registry);
    }
    if let Some(file) = request.file.as_ref().and_then(LispString::as_utf8_str) {
        query = query.with_file(file);
    }
    if let Some(postscript_name) = request
        .postscript_name
        .as_ref()
        .and_then(LispString::as_utf8_str)
    {
        query = query.with_postscript_name(postscript_name);
    }
    if let Some(language) = request.lang.as_ref().and_then(LispString::as_utf8_str) {
        query = query.with_language(language);
    }
    if let Some(weight) = request.weight {
        query = query.with_weight(weight.css_weight());
    }
    if let Some(slant) = request.slant {
        query = query.with_slant(slant);
    }
    if let Some(width) = request.width {
        query = query.with_width(width);
    }
    if let Some(otf) = request.otf.as_ref() {
        query = query.with_otf(otf.clone());
    }
    if let Some(script) = request.script.as_ref() {
        query = query.with_script(script.clone());
    }
    query
}

fn font_listing_pixel_size(
    sizing: FontSizing,
    size: neovm_core::emacs_core::eval::FontOpeningSize,
) -> u32 {
    match sizing.font_opening_size(size) {
        OpeningPx::Exact(pixels) => pixels.get(),
        // GNU `font_list_entities` treats pixel size 0 as no size constraint.
        OpeningPx::DriverChosen(_) => 0,
    }
}

fn font_listing_entity_query(
    request: &FontSpecResolveRequest,
) -> Option<neomacs_layout_engine::font::resolver::FontEntityQuery> {
    if let Some(family) = request.family.as_ref() {
        neomacs_layout_engine::font_backend::FontFamilyName::new(family.as_utf8_str()?)?;
    }
    Some(font_entity_query(request))
}

fn core_font_entity_metadata_match(
    identity: &neomacs_display_protocol::font::ResolvedFontIdentity,
    metadata: &neomacs_layout_engine::font_backend::PlatformFontMetadata,
    registry: Option<&str>,
    driver: Option<neovm_core::emacs_core::intern::SymId>,
    coverage_handle: Option<FontEntityHandle>,
) -> ResolvedFontSpecMatch {
    ResolvedFontSpecMatch {
        coverage_handle,
        driver,
        family: LispString::from_utf8(&metadata.family),
        foundry: metadata.foundry.as_deref().map(LispString::from_utf8),
        registry: registry.map(LispString::from_utf8),
        file: identity.file_path.as_deref().map(LispString::from_utf8),
        weight: metadata.weight.map(FontWeight::from_css_weight),
        slant: Some(metadata.slant),
        width: metadata.width,
        spacing: metadata.spacing,
        postscript_name: identity
            .postscript_name
            .as_deref()
            .map(LispString::from_utf8),
        size: entity_pixel_size(metadata.size),
    }
}

/// GNU `FONT_SIZE_INDEX` for a listed face, once discovery has classified it.
fn entity_pixel_size(
    size: neomacs_layout_engine::font_backend::PlatformFontSize,
) -> Option<neovm_core::emacs_core::eval::EntityPixelSize> {
    use neomacs_layout_engine::font_backend::PlatformFontSize;
    use neovm_core::emacs_core::eval::EntityPixelSize;
    match size {
        PlatformFontSize::Scalable => Some(EntityPixelSize::Scalable),
        PlatformFontSize::Fixed { device_ppem_26_6 } => {
            std::num::NonZeroU32::new(device_ppem_26_6 >> 6).map(EntityPixelSize::Fixed)
        }
        PlatformFontSize::Unknown => None,
    }
}

fn core_font_entity_match(
    catalog: &mut FontEntityCatalog,
    entity: neomacs_layout_engine::font::resolver::ResolvedFontEntity,
) -> ResolvedFontSpecMatch {
    core_font_entity_metadata_match(
        &entity.matched.identity,
        &entity.matched.metadata,
        entity.registry.as_deref(),
        entity.driver,
        catalog.intern(neomacs_layout_engine::font_backend::ListedFace::Finalized(
            entity.matched.clone(),
        )),
    )
}

fn core_listed_font_entity_match(
    catalog: &mut FontEntityCatalog,
    entity: neomacs_layout_engine::font::resolver::ListedEntity,
) -> ResolvedFontSpecMatch {
    core_font_entity_metadata_match(
        entity.face.identity(),
        entity.face.metadata(),
        entity.registry.as_deref(),
        entity.driver,
        catalog.intern(entity.face.clone()),
    )
}

fn core_listed_font_entity_preview(
    entity: &neomacs_layout_engine::font::resolver::ListedFontCandidate,
) -> neovm_core::emacs_core::eval::ListedFontEntity {
    use neomacs_layout_engine::font_backend::PlatformFontSize;
    let size = entity.candidate.metadata.size;
    neovm_core::emacs_core::eval::ListedFontEntity {
        font: core_font_entity_metadata_match(
            &entity.candidate.identity,
            &entity.candidate.metadata,
            entity.registry.as_deref(),
            entity.driver,
            None,
        ),
        average_width: (size == PlatformFontSize::Scalable).then_some(0),
    }
}

fn core_visit_listed_font_entities(
    service: &FontMetricsService,
    catalog: &mut FontEntityCatalog,
    query: &neomacs_layout_engine::font::resolver::FontEntityQuery,
    constraints: &neomacs_layout_engine::font::resolver::FontEntityListConstraints,
    prefer: Option<(
        &neomacs_layout_engine::font::resolver::FontEntityQuery,
        &neomacs_layout_engine::font::resolver::FontEntityListConstraints,
    )>,
    maximum: Option<usize>,
    mut filter: Option<&mut neovm_core::emacs_core::eval::FontListFilter<'_>>,
) -> Result<
    Vec<neovm_core::emacs_core::eval::ListedFontEntity>,
    neovm_core::emacs_core::eval::FontListError,
> {
    use neomacs_layout_engine::font_backend::PlatformFontSize;
    use neovm_core::emacs_core::eval::FontListError;
    let mut result = Vec::new();
    let mut accepts =
        |entity: &neomacs_layout_engine::font::resolver::ListedFontCandidate| match filter.as_mut()
        {
            Some(filter) => filter(&core_listed_font_entity_preview(entity)),
            None => Ok(true),
        };
    service
        .try_visit_font_entities(
            query,
            constraints,
            prefer,
            maximum,
            Some(&mut accepts),
            &mut |entity| {
                let size = entity.face.metadata().size;
                result.push(neovm_core::emacs_core::eval::ListedFontEntity {
                    average_width: (size == PlatformFontSize::Scalable).then_some(0),
                    font: core_listed_font_entity_match(catalog, entity),
                });
                std::ops::ControlFlow::Continue(())
            },
        )
        .map_err(FontListError::Filter)?;
    Ok(result)
}

/// Entity selections survive ordinary cache invalidation. Repeated selections
/// share a handle; retained assets keep native-memory faces alive. Indices are
/// never reused, so an old Lisp entity cannot silently become a different face.
///
/// A listed face may still be [`ListedFace::Deferred`]; it is materialized
/// once, on its first use, and the result replaces the entry.
#[derive(Default)]
struct FontEntityCatalog {
    handles: HashMap<neomacs_display_protocol::font::ResolvedFontIdentity, FontEntityHandle>,
    entries: Vec<neomacs_layout_engine::font_backend::ListedFace>,
}

impl FontEntityCatalog {
    fn intern(
        &mut self,
        face: neomacs_layout_engine::font_backend::ListedFace,
    ) -> Option<FontEntityHandle> {
        if let Some(handle) = self.handles.get(face.identity()) {
            // A finalized face supersedes a deferred entry for the same face.
            if let neomacs_layout_engine::font_backend::ListedFace::Finalized(_) = &face
                && let Some(entry) = self.entries.get_mut((handle.get() - 1) as usize)
            {
                *entry = face;
            }
            return Some(*handle);
        }
        let handle =
            FontEntityHandle::new(u32::try_from(self.entries.len()).ok()?.checked_add(1)?)?;
        self.handles.insert(face.identity().clone(), handle);
        self.entries.push(face);
        Some(handle)
    }

    /// The exact face `handle` names, materialized on first use.
    fn resolve(
        &mut self,
        handle: FontEntityHandle,
        service: &FontMetricsService,
    ) -> Option<neomacs_layout_engine::font_backend::PlatformFontMatch> {
        use neomacs_layout_engine::font_backend::ListedFace;
        let entry = self.entries.get_mut((handle.get() - 1) as usize)?;
        match entry {
            ListedFace::Finalized(matched) => Some(matched.clone()),
            ListedFace::Deferred(_) => {
                let matched = service.finalize_listed_face(entry.clone())?;
                *entry = ListedFace::Finalized(matched.clone());
                Some(matched)
            }
        }
    }
}

/// How [`PrimaryWindowDisplayHost::send_render_command_with_policy`] handles a
/// disconnected render-command channel (render loop already exited).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisconnectedRenderPolicy {
    /// Report an error when the renderer has exited (e.g., creating windows,
    /// mutating live window geometry, or awaiting a renderer reply).
    Error,
    /// Treat a disconnected channel as a no-op (e.g., frame teardown, passive
    /// focus-redirect/opacity refreshes, and tooltip/popup dismissal: once the
    /// render loop has exited, its native surfaces are already gone).
    Ignore,
}

struct PrimaryWindowDisplayHost {
    resources: neomacs_display_runtime::gui_resources::GuiResources,
    system_fonts: neovm_core::emacs_core::display_host::SystemFonts,
    tooltip_client: neomacs_display_protocol::tooltip::TooltipClient,
    cmd_tx: neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: Option<GuiEventLoopWaker>,
    font_sizing: FontSizing,
    primary_frame: PrimaryFrame,
    gui_startup: Option<GuiStartupParameters>,
    /// X11 window ids published by the render thread, keyed by Emacs frame id.
    native_window_ids: neomacs_display_runtime::thread_comm::SharedNativeWindowIds,
    frame_monitors: neomacs_display_protocol::monitor::FrameMonitors,
    /// Whether the native backend is X11 (only then are window ids published).
    x11_backend: bool,
    last_window_titles: Mutex<HashMap<neovm_core::window::FrameId, LispString>>,
    last_geometry_hints:
        Mutex<HashMap<neovm_core::window::FrameId, neovm_core::window::GuiFrameGeometryHints>>,
    display_identity: Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
    font_metrics: Option<FontMetricsService>,
    font_entities: FontEntityCatalog,
    primary_window_size: SharedPrimaryWindowSize,
    image_catalog: Rc<AsyncImageCatalog>,
    video: VideoHostState,
    resolved_webkits: Mutex<HashMap<WebKitResolveRequest, ResolvedWebKit>>,
    resolved_surfaces: Mutex<ResolvedSurfaceMemo>,
    /// Renderer-published effective availability. Requested shader state is
    /// retained separately so hardware recovery can restore it.
    render_capabilities: Arc<SharedRenderCapabilities>,
    frame_opacity: Arc<Mutex<neomacs_display_runtime::thread_comm::FrameOpacityState>>,
    /// The exact shader requested by Lisp. This is one transactionally
    /// updated value so installation state, source, and live uniforms cannot
    /// drift. It survives temporary quality-policy suppression and device
    /// loss; renderer state does not.
    requested_frame_shader: Mutex<Option<RequestedFrameShader>>,
    #[cfg(feature = "neo-term")]
    terminal_state: TerminalHostState,
    platform: PlatformHostState,
}

/// The native primary can be assigned once, and a retired assignment cannot
/// accidentally become an opening frame again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryFrame {
    Awaiting,
    Claimed(neovm_core::emacs_core::display_host::OpeningGuiFrameToken),
    Adopted(FrameId),
    Retired,
}

impl PrimaryFrame {
    fn is_awaiting(self) -> bool {
        matches!(self, Self::Awaiting)
    }

    fn is_awaiting_or_claimed(self) -> bool {
        matches!(self, Self::Awaiting | Self::Claimed(_))
    }

    fn id(self) -> Option<FrameId> {
        match self {
            Self::Adopted(frame) => Some(frame),
            Self::Awaiting | Self::Claimed(_) | Self::Retired => None,
        }
    }
}

static NEXT_OPENING_GUI_FRAME_CLAIM: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

struct GuiStartupParameters {
    display: BootstrapDisplayConfig,
    preferred_font: Option<String>,
    /// Owns the first-window handshake the render loop waits on. It lives HERE,
    /// beside `publisher`, because that is only a weak reference into it:
    /// keeping both in one struct is what stops a later edit from storing the
    /// weak half without the strong one. Dropping the owner disconnects the
    /// render loop, which reads that as "the evaluator exited before creating a
    /// GUI frame" and asks Emacs to shut down. Held, never read.
    #[allow(dead_code)]
    initial_window: startup_frame::InitialWindowOwner,
    publisher: startup_frame::InitialWindowPublisher,
    primary_frame: Arc<Mutex<Option<FrameId>>>,
    pending_request: Option<GuiFrameHostRequest>,
    /// Outer position requested for the adopted frame before its window is
    /// published.  Held here like the rest of `pending_request`, so a frame
    /// abandoned before publication leaves nothing for a later one to inherit.
    pending_position: Option<neomacs_display_protocol::WindowPlacement>,
    /// `icon-type` requested before the opening window is published. Held
    /// with `pending_request` so an abandoned constructor does not leave an
    /// icon on the next frame.
    pending_icon: Option<WindowIconCommand>,
    /// The file for the title bar, known before the opening window is
    /// published.
    pending_represented_file: Option<String>,
    /// `ns-appearance` requested before the opening window is published.
    pending_appearance: Option<neomacs_display_protocol::NativeWindowAppearance>,
    /// `ns-transparent-titlebar` requested before the opening window is published.
    pending_transparent_titlebar: Option<bool>,
    /// Session-level graphical window identity (`x-resource-name` /
    /// `x-resource-class`) captured when `x-open-connection` initializes the
    /// display connection.
    window_identity: Option<neomacs_display_runtime::render_thread::WindowIdentity>,
}

#[derive(Clone)]
struct RequestedFrameShader {
    request: FrameShaderRequestId,
    source: String,
    language: RendererShaderLanguage,
    uniforms: Vec<SurfaceUniformInit>,
}

impl RequestedFrameShader {
    fn as_render_command_payload(
        &self,
    ) -> (String, RendererShaderLanguage, Vec<SurfaceUniformInit>) {
        (self.source.clone(), self.language, self.uniforms.clone())
    }

    fn update_uniform(&mut self, name: &str, value: [f32; 4]) {
        if let Some(uniform) = self
            .uniforms
            .iter_mut()
            .find(|uniform| uniform.name == name)
        {
            uniform.value = value;
        }
    }
}

/// Per-editor neo-term ownership state. IDs and lifecycle records must not be
/// process-global: independent editor instances in one process remain isolated.
#[cfg(feature = "neo-term")]
struct TerminalHostState {
    shared: SharedTerminals,
    next_id: Cell<Option<TerminalId>>,
}

#[cfg(feature = "neo-term")]
impl TerminalHostState {
    fn new(shared: SharedTerminals) -> Self {
        Self {
            shared,
            next_id: Cell::new(TerminalId::new(HOST_TERMINAL_ID_START)),
        }
    }

    fn allocate(&self) -> Result<TerminalId, String> {
        let id = self
            .next_id
            .get()
            .ok_or_else(|| "neo-term id allocator exhausted".to_owned())?;
        self.next_id
            .set(id.get().checked_add(1).and_then(TerminalId::new));
        Ok(id)
    }

    fn require_active(&self, id: TerminalId) -> Result<(), String> {
        self.shared.require_active(id)
    }

    fn visible_text(&self, id: TerminalId) -> Result<Option<String>, String> {
        self.shared.visible_text(id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrimaryWindowSize {
    width: u32,
    height: u32,
}

type SharedPrimaryWindowSize = Arc<Mutex<PrimaryWindowSize>>;

const HOST_WEBKIT_ID_START: u32 = 0x6000_0000;
static HOST_WEBKIT_ID_ALLOCATOR: AtomicU32 = AtomicU32::new(HOST_WEBKIT_ID_START);

fn next_host_webkit_id() -> WebViewId {
    WebViewId::new(HOST_WEBKIT_ID_ALLOCATOR.fetch_add(1, Ordering::Relaxed))
}

fn webview_create(id: WebViewId, width: u32, height: u32) -> WebViewCreate {
    WebViewCreate {
        id,
        storage: StoragePartition::Persistent(WebProfileId::new(1)),
        relationship: BrowsingRelationship::Independent,
        initial_size: WebContentSize::new(width.max(1), height.max(1))
            .expect("max(1) produces valid webview dimensions"),
        policy: WebViewPolicy::default(),
        initial_navigation: None,
    }
}

const HOST_SURFACE_ID_START: u32 = 0x7000_0000;
static HOST_SURFACE_ID_ALLOCATOR: AtomicU32 = AtomicU32::new(HOST_SURFACE_ID_START);

fn next_host_surface_id() -> u32 {
    HOST_SURFACE_ID_ALLOCATOR.fetch_add(1, Ordering::Relaxed)
}

#[cfg(feature = "neo-term")]
const HOST_TERMINAL_ID_START: u32 = 0x4000_0000;

fn renderer_shader_language(language: ShaderSurfaceLanguage) -> RendererShaderLanguage {
    match language {
        ShaderSurfaceLanguage::Wgsl => RendererShaderLanguage::Wgsl,
        ShaderSurfaceLanguage::Glsl => RendererShaderLanguage::Glsl,
    }
}

fn renderer_channel_source(
    channel: Option<(SurfaceChannelKind, u32)>,
) -> Option<RendererChannelSource> {
    channel.map(|(kind, id)| match kind {
        SurfaceChannelKind::Surface => RendererChannelSource::Surface(id),
        SurfaceChannelKind::Image => {
            RendererChannelSource::Image(neomacs_display_protocol::ImageId::new(id))
        }
        SurfaceChannelKind::Video => RendererChannelSource::Video(id),
    })
}

/// Validate + compose a user surface shader in either dialect on the Lisp
/// thread (errors become Lisp signals); returns the composed module source.
///
/// The typed refusal is flattened to its `Display` text here because a Lisp
/// signal carries a string: the distinction the type draws is for Rust callers
/// that can act on it, and neither of these two can.
fn validate_surface_shader(
    language: ShaderSurfaceLanguage,
    source: &str,
    uniforms: &[(String, u8)],
) -> Result<String, String> {
    // Nothing declares a contract yet, so every shader is composed against the
    // prelude this build ships.
    let contract = SurfaceContract::default();
    match language {
        ShaderSurfaceLanguage::Wgsl => validate_surface_wgsl(source, uniforms, contract),
        ShaderSurfaceLanguage::Glsl => validate_surface_glsl(source, uniforms, contract),
    }
    .map_err(|err| err.to_string())
}

fn read_primary_window_size(shared: &SharedPrimaryWindowSize) -> PrimaryWindowSize {
    match shared.lock() {
        Ok(state) => *state,
        Err(poisoned) => *poisoned.into_inner(),
    }
}

fn wait_initial_monitor_snapshot(
    shared: &SharedMonitorInfo,
) -> Vec<neovm_core::emacs_core::builtins::NeomacsMonitorInfo> {
    let (lock, ready) = &**shared;
    let monitors = match lock.lock() {
        Ok(guard) => match ready.wait_timeout_while(guard, Duration::from_secs(2), |monitors| {
            monitors.is_empty()
        }) {
            Ok((guard, _)) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().0.clone(),
        },
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    input_bridge::convert_monitor_infos(&monitors)
}

fn prime_initial_monitor_snapshot(shared: &SharedMonitorInfo) {
    neovm_core::emacs_core::builtins::set_neomacs_monitor_info(wait_initial_monitor_snapshot(
        shared,
    ));
}

fn record_primary_window_resize(shared: &SharedPrimaryWindowSize, event: &DisplayInputEvent) {
    let DisplayInputEvent::WindowResize {
        width,
        height,
        scale_factor: _,
        emacs_frame_id,
    } = event
    else {
        return;
    };

    if *emacs_frame_id != 0 || *width == 0 || *height == 0 {
        return;
    }

    match shared.lock() {
        Ok(mut state) => {
            state.width = *width;
            state.height = *height;
        }
        Err(poisoned) => {
            let mut state = poisoned.into_inner();
            state.width = *width;
            state.height = *height;
        }
    }
}

impl PrimaryWindowDisplayHost {
    /// The exact face a Lisp font entity names, materialized on first use.
    fn font_entity(
        &mut self,
        handle: FontEntityHandle,
    ) -> Option<neomacs_layout_engine::font_backend::PlatformFontMatch> {
        let _ = self.synchronized_font_metrics();
        let service = self.font_metrics.as_ref()?;
        self.font_entities.resolve(handle, service)
    }

    /// GNU `Ffont_family_list` for a frame whose `font_driver_list` is
    /// DRIVERS (`neomacs_layout_engine::font_backend::family_list`).  A frame
    /// that registered no drivers (a test fixture without a display identity)
    /// lists as its port's default `font-backend` would.
    fn frame_font_families(
        &mut self,
        drivers: &[neovm_core::font_driver::FontDriverKind],
    ) -> Vec<AvailableFontFamilyName> {
        use neomacs_layout_engine::font_backend::family_list::{
            FamilyEnumeration, compose_frame_family_list,
        };
        use neovm_core::font_driver::{FontDriverKind, FontDriverRequest, FrameFontDrivers};
        let display_identity = self.display_identity.clone();
        let default_order;
        let drivers = if drivers.is_empty() {
            let backend = self
                .display_identity
                .as_ref()
                .map(|identity| identity.backend());
            default_order = backend
                .and_then(neovm_core::emacs_core::font::font_driver_port)
                .map(|port| {
                    let mut list = FrameFontDrivers::registered(port);
                    list.update(
                        &FontDriverRequest::Defaults,
                        FontDriverKind::builtin_superseded_by,
                    );
                    list.list_order().collect::<Vec<_>>()
                })
                .unwrap_or_default();
            default_order.as_slice()
        } else {
            drivers
        };
        let listed = |families: Vec<neomacs_layout_engine::font_backend::FontFamilyName>| {
            families
                .into_iter()
                .filter_map(|family| AvailableFontFamilyName::from_utf8(family.as_str()))
                .collect::<Vec<_>>()
        };
        let mut native = None;
        let mut native_families = |service: &mut FontMetricsService| {
            native
                .get_or_insert_with(|| listed(service.list_font_families()))
                .clone()
        };
        let service = self.synchronized_font_metrics();
        compose_frame_family_list(drivers.iter().copied(), |enumeration| match enumeration {
            // Fontconfig and CoreText are this platform's native catalog.
            FamilyEnumeration::Fontconfig | FamilyEnumeration::CoreText => native_families(service),
            FamilyEnumeration::XCore => {
                PlatformHostState::x11_core_font_families(display_identity.as_ref())
            }
            FamilyEnumeration::GdiOpenTypeUnicode | FamilyEnumeration::GdiAllFaces => {
                PlatformHostState::w32_gdi_font_families(enumeration)
            }
        })
    }

    fn synchronized_font_metrics(&mut self) -> &mut FontMetricsService {
        let binding = &self.display_identity;
        let dpi = self.font_sizing.layout_dpi();
        let service = self.font_metrics.get_or_insert_with(|| {
            let mut service = FontMetricsService::new();
            if let Some(identity) = binding {
                service.set_display_identity(identity.clone());
            }
            service
        });
        // `font-at` opens through this host service, not the layout engine.
        // A float font-spec `:size` uses this dpi; an integer `:size` does not.
        service.set_point_dpi(dpi);
        let _ = service.synchronize_font_catalog();
        service
    }

    fn pending_primary_request_mut(
        &mut self,
        frame_id: FrameId,
    ) -> Option<&mut GuiFrameHostRequest> {
        if self.primary_frame.id() != Some(frame_id) {
            return None;
        }
        let startup = self.gui_startup.as_mut()?;
        if !startup.publisher.is_waiting() {
            return None;
        }
        startup.pending_request.as_mut()
    }

    fn frame_ref_for_gui_frame(&self, frame_id: FrameId) -> FrameRef {
        if self.primary_frame.is_awaiting() || self.primary_frame.id() == Some(frame_id) {
            FrameRef::Primary
        } else {
            FrameRef::Frame(frame_id.0)
        }
    }

    fn send_render_command(
        &self,
        command: RenderCommand,
        error_context: &str,
    ) -> Result<(), String> {
        self.send_render_command_with_policy(
            command,
            error_context,
            DisconnectedRenderPolicy::Error,
        )
    }

    fn send_render_command_with_policy(
        &self,
        command: RenderCommand,
        error_context: &str,
        disconnected_policy: DisconnectedRenderPolicy,
    ) -> Result<(), String> {
        match self.cmd_tx.send(command) {
            Ok(()) => {
                if let Some(waker) = &self.render_waker {
                    waker.wake();
                }
                Ok(())
            }
            Err(err) => match disconnected_policy {
                DisconnectedRenderPolicy::Error => Err(format!("{error_context}: {err}")),
                DisconnectedRenderPolicy::Ignore => {
                    tracing::debug!(
                        context = error_context,
                        "ignoring render command after display render loop disconnected"
                    );
                    Ok(())
                }
            },
        }
    }

    /// Block until the render thread publishes FRAME_ID's X11 window ids.
    ///
    /// Additional top-level windows are realized asynchronously on the render
    /// thread.  `x-create-frame` must not return before the frame carries its
    /// `window-id`/`outer-window-id`, otherwise `frame-parameter` readers (and
    /// X clients built on them) observe nil.  The wait is bounded so a failed
    /// realization degrades to nil instead of hanging the evaluator.
    fn await_native_window_ids(&self, frame_id: FrameId) {
        const TIMEOUT: Duration = Duration::from_secs(2);
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let ready = self
                .native_window_ids
                .lock()
                .map(|ids| ids.contains_key(&frame_id.0))
                .unwrap_or(false);
            if ready {
                return;
            }
            if Instant::now() >= deadline {
                tracing::warn!(
                    frame_id = frame_id.0,
                    "timed out waiting for GUI frame X11 window ids"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn await_clipboard_reply<T>(
        &self,
        command: ClipboardCommand,
        reply: crossbeam_channel::Receiver<Result<T, SelectionError>>,
        context: &str,
    ) -> Result<T, SelectionError> {
        let operation = command.operation();
        self.send_render_command(RenderCommand::Clipboard(command), context)
            .map_err(|detail| SelectionError::Transport { operation, detail })?;
        reply
            .recv_timeout(CLIPBOARD_REPLY_TIMEOUT)
            .map_err(|err| SelectionError::Transport {
                operation,
                detail: format!("{context}: {err}"),
            })?
    }

    fn realize_gui_frame_inner(
        &mut self,
        request: GuiFrameHostRequest,
        adopt_primary: bool,
    ) -> Result<(), String> {
        let title_string = request.title.as_utf8_str().unwrap_or("Neomacs").to_owned();
        tracing::debug!(
            "PrimaryWindowDisplayHost::realize_gui_frame fid=0x{:x} adopt_primary={} size={}x{} title={}",
            request.frame_id.0,
            adopt_primary,
            request.width,
            request.height,
            title_string
        );
        if adopt_primary {
            self.primary_frame = PrimaryFrame::Adopted(request.frame_id);
            let preparing = if let Some(startup) = &mut self.gui_startup
                && startup.publisher.is_waiting()
            {
                *startup
                    .primary_frame
                    .lock()
                    .map_err(|error| error.to_string())? = Some(request.frame_id);
                startup.pending_request = Some(request.clone());
                true
            } else {
                false
            };
            if !preparing {
                self.send_render_command(
                    RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                        frame: FrameRef::Primary,
                        title: title_string.clone(),
                    }),
                    "failed to update primary window title",
                )?;
                self.send_render_command(
                    RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
                        frame: FrameRef::Primary,
                        geometry_hints: request.geometry_hints,
                    }),
                    "failed to update primary window geometry hints",
                )?;
                self.send_render_command(
                    RenderCommand::Window(WindowCommand::AdoptPrimaryFrame {
                        frame: FrameRef::Frame(request.frame_id.0),
                    }),
                    "failed to adopt primary GUI frame",
                )?;
                if let Some(fullscreen) = request.fullscreen {
                    self.send_render_command(
                        RenderCommand::Window(WindowCommand::SetWindowFullscreen {
                            frame: FrameRef::Primary,
                            mode: render_fullscreen_mode(fullscreen),
                            style: request.fullscreen_style,
                        }),
                        "failed to set primary GUI frame fullscreen mode",
                    )?;
                }
            }
        } else {
            let fullscreen_frame = FrameRef::Frame(request.frame_id.0);
            self.send_render_command(
                RenderCommand::Window(WindowCommand::CreateWindow {
                    frame: FrameRef::Frame(request.frame_id.0),
                    width: request.width,
                    height: request.height,
                    title: title_string,
                    geometry_hints: request.geometry_hints,
                    override_redirect: request.override_redirect,
                    visibility: request.visibility.into(),
                    decorated: request.decorated,
                    background: request
                        .background
                        .map(neovm_core::emacs_core::InitialFrameBackground::to_linear_color),
                }),
                "failed to create additional GUI window",
            )?;
            if self.x11_backend {
                self.await_native_window_ids(request.frame_id);
            }
            if let Some(fullscreen) = request.fullscreen {
                self.send_render_command(
                    RenderCommand::Window(WindowCommand::SetWindowFullscreen {
                        frame: fullscreen_frame,
                        mode: render_fullscreen_mode(fullscreen),
                        style: request.fullscreen_style,
                    }),
                    "failed to set GUI frame fullscreen mode",
                )?;
            }
        }
        self.last_window_titles
            .lock()
            .map_err(|err| format!("failed to cache GUI frame title: {err}"))?
            .insert(request.frame_id, request.title);
        self.last_geometry_hints
            .lock()
            .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?
            .insert(request.frame_id, request.geometry_hints);
        Ok(())
    }
}

fn render_fullscreen_mode(fullscreen: FrameFullscreen) -> WindowFullscreenMode {
    match fullscreen {
        FrameFullscreen::Windowed => WindowFullscreenMode::None,
        FrameFullscreen::Fullboth => WindowFullscreenMode::Fullboth,
        FrameFullscreen::Fullscreen => WindowFullscreenMode::Fullscreen,
        FrameFullscreen::Fullwidth => WindowFullscreenMode::Fullwidth,
        FrameFullscreen::Fullheight => WindowFullscreenMode::Fullheight,
        FrameFullscreen::Maximized => WindowFullscreenMode::Maximized,
    }
}

struct RenderLoopMainThreadExecutor {
    cmd_tx: neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: GuiEventLoopWaker,
    render_state: SharedImageRenderState,
}

impl neomacs_display_protocol::MainThreadExecutor for RenderLoopMainThreadExecutor {
    fn dispatch(&self, task: neomacs_display_protocol::MainThreadTask) -> Result<(), String> {
        if self.render_state.renderer_exited() {
            return Err("render thread has already exited".to_owned());
        }
        #[cfg(target_os = "macos")]
        {
            // Outside blocking `cmd_rx` modal holds (like `menuNeedsUpdate:`),
            // schedule on macOS's GCD main queue so the task executes on OS
            // Thread 0 *between* `winit` callbacks when `EventHandler` is
            // unborrowed — allowing `MacOsRunLoopPump` to deliver native AppKit
            // keyboard/mouse events for `read-event`/minibuffer prompts without
            // hitting winit's re-entrancy panic.
            if !neomacs_display_runtime::render_thread::macos_main_thread::in_cmd_rx_hold() {
                neomacs_display_runtime::render_thread::macos_main_thread::dispatch_on_macos_main_runloop(
                    task,
                );
                return Ok(());
            }
        }
        self.cmd_tx
            .send(RenderCommand::Lifecycle(
                LifecycleCommand::RunMainThreadTask(task),
            ))
            .map_err(|_| "render thread command channel disconnected".to_owned())?;
        self.render_waker.wake();
        Ok(())
    }

    fn wake_pump(&self) {
        #[cfg(target_os = "macos")]
        {
            neomacs_display_runtime::render_thread::macos_main_thread::wake_macos_main_runloop();
        }
        let _ = self.cmd_tx.try_send(RenderCommand::Lifecycle(
            LifecycleCommand::WakeMainThreadPump,
        ));
        self.render_waker.wake();
    }
}

/// Reaches a daemon's main thread, which outlives its render loop. Tasks go to
/// the main run loop, which runs them even if the render loop ends first. Only
/// a native menu that holds that thread needs the render loop's own channel.
#[cfg(target_os = "macos")]
struct LateRenderLoopExecutor {
    render_loop: RenderLoopMainThreadExecutor,
}

#[cfg(target_os = "macos")]
impl neomacs_display_protocol::MainThreadExecutor for LateRenderLoopExecutor {
    fn dispatch(&self, task: neomacs_display_protocol::MainThreadTask) -> Result<(), String> {
        use neomacs_display_protocol::MainThreadExecutor;
        use neomacs_display_runtime::render_thread::macos_main_thread::in_cmd_rx_hold;

        if in_cmd_rx_hold() {
            self.render_loop.dispatch(task)
        } else {
            MainThreadExecutor::dispatch(&render_loop_host::main_thread::MainRunLoopExecutor, task)
        }
    }

    fn wake_pump(&self) {
        neomacs_display_protocol::MainThreadExecutor::wake_pump(&self.render_loop);
    }
}

/// Bridges `neovm-value`'s GC finalizer dispatch hook onto the GUI
/// `MainThreadExecutor` so `MainThreadCooperative` `UserPtrObj` and
/// `ModuleFunctionObj` finalizers release AppKit/WebKit objects on OS Thread 0.
struct GuiMainThreadFinalizerDispatcher {
    executor: Arc<dyn neomacs_display_protocol::MainThreadExecutor>,
}

impl neovm_core::MainThreadFinalizerDispatcher for GuiMainThreadFinalizerDispatcher {
    unsafe fn dispatch_finalizer(
        &self,
        finalizer: unsafe extern "C" fn(*mut std::ffi::c_void),
        data: *mut std::ffi::c_void,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            if neomacs_display_runtime::render_thread::macos_main_thread::is_os_main_thread() {
                // SAFETY: already on OS Thread 0; caller upholds finalizer validity.
                unsafe { finalizer(data) };
                return true;
            }
        }
        let data_addr = data as usize;
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let task = neomacs_display_protocol::MainThreadTask::new(move |_| {
            // SAFETY: `data_addr` carries the exact pointer handed to this
            // finalizer; per GNU `emacs-module.h`, `emacs_finalizer` cannot
            // re-enter `emacs_env` or GC.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                finalizer(data_addr as *mut std::ffi::c_void);
            }));
            let _ = done_tx.send(());
        });
        if self.executor.dispatch(task).is_err() {
            return false;
        }
        // Only report handled if the main-thread task actually executed and
        // signaled completion; if the task was dropped (e.g. renderer teardown),
        // returning `false` lets `invoke_module_finalizer` fall back cleanly.
        done_rx.recv().is_ok()
    }
}

impl DisplayHost for PrimaryWindowDisplayHost {
    fn main_thread_executor(
        &self,
    ) -> Option<Arc<dyn neomacs_display_protocol::MainThreadExecutor>> {
        if self.image_catalog.render_state().renderer_exited() {
            return None;
        }
        let render_waker = self.render_waker.as_ref()?.clone();
        Some(Arc::new(RenderLoopMainThreadExecutor {
            cmd_tx: self.cmd_tx.clone(),
            render_waker,
            render_state: self.image_catalog.render_state().clone(),
        }))
    }

    /// Validate daemon admission against the connection owned by this host;
    /// accepting a name never opens a second native connection.
    fn graphical_connection_identity(
        &self,
        display: Option<&str>,
    ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
        let Some(startup) = &self.gui_startup else {
            return Ok(None);
        };
        let BootstrapDisplayKind::Gui { identity, .. } = &startup.display.kind else {
            return Ok(None);
        };
        // A frame admitted here would publish into a channel nobody reads.
        if self.image_catalog.render_state().renderer_exited() {
            return Err("graphical connection closed".to_owned());
        }
        // GNU's Nextstep port has one window server and opens it under any name
        // (`src/nsterm.m:5940`, `ns_term_init`); `emacsclient` asks for "ns".
        if let Some(display) = display
            && identity.backend() != neomacs_display_protocol::GraphicalBackend::Cocoa
            && display != identity.terminal_name()
        {
            return Err(format!(
                "Display {display} can’t be opened: daemon is connected to {}",
                identity.terminal_name()
            ));
        }
        Ok(Some(identity.clone()))
    }

    #[cfg(target_os = "linux")]
    fn refresh_monitor_workareas(
        &mut self,
        monitors: &mut [neovm_core::emacs_core::builtins::NeomacsMonitorInfo],
    ) {
        self.platform.refresh_monitor_workareas(monitors);
    }

    fn fail_pending_gui_startup(&mut self, error: String) -> bool {
        let Some(startup) = self.gui_startup.as_ref() else {
            return false;
        };
        if !startup.publisher.is_waiting() {
            return false;
        }
        startup.publisher.fail(error);
        true
    }

    /// Resolve graphical defaults even when a daemon's surviving selected
    /// frame belongs to the initial terminal after the primary GUI closes.
    fn prepare_initial_gui_frame(
        &mut self,
    ) -> Result<Option<neovm_core::emacs_core::display_host::InitialGuiFrameDefaults>, String> {
        // A client can reopen a GUI frame after the native primary has been
        // retired. Its font and display still come from this connection,
        // rather than the surviving initial TTY frame.
        let Some(startup) = self.gui_startup.as_ref() else {
            return Ok(None);
        };
        let Some(font) =
            startup_font::StartupFont::select(&startup.display, startup.preferred_font.as_deref())
        else {
            let error = startup_frame::StartupFrameError::NoUsableFont.to_string();
            return Err(error);
        };
        let BootstrapDisplayKind::Gui { identity, .. } = &startup.display.kind else {
            return Err("initial GUI frame requires a graphical connection".into());
        };
        let (width, height) = startup_dimensions_for_gui(font.metrics(), identity);
        let selected = font.into_selected();
        let height_tenths = startup
            .display
            .font_sizing()
            .face_height_tenths_for_layout_pixels(selected.metrics.pixel_size.max(1));
        Ok(Some(
            neovm_core::emacs_core::display_host::InitialGuiFrameDefaults {
                display: identity.clone(),
                font: ResolvedFrameFont {
                    font: core_opened_font_from_selection(selected, |file, face_index| {
                        self.font_otf_capability(file, face_index).ok().flatten()
                    }),
                    height_tenths,
                },
                size: GuiFrameHostSize { width, height },
            },
        ))
    }

    fn prepare_or_claim_initial_gui_frame(
        &mut self,
        claim_opening: bool,
        need_defaults_if_not_claimed: bool,
    ) -> Result<neovm_core::emacs_core::display_host::OpeningGuiFrameClaim, String> {
        if claim_opening && self.primary_frame.is_awaiting() {
            let defaults = self.prepare_initial_gui_frame()?;
            let primary_size = self.current_primary_window_size();
            let raw =
                NEXT_OPENING_GUI_FRAME_CLAIM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let token = neovm_core::emacs_core::display_host::OpeningGuiFrameToken::new(raw);
            self.primary_frame = PrimaryFrame::Claimed(token);
            return Ok(
                neovm_core::emacs_core::display_host::OpeningGuiFrameClaim::Claimed {
                    token,
                    defaults,
                    primary_size,
                },
            );
        }
        let defaults = if need_defaults_if_not_claimed {
            self.prepare_initial_gui_frame()?
        } else {
            None
        };
        let primary_size = self.current_primary_window_size();
        Ok(
            neovm_core::emacs_core::display_host::OpeningGuiFrameClaim::NotClaimed {
                defaults,
                primary_size,
            },
        )
    }

    fn release_opening_gui_frame_claim(
        &mut self,
        token: neovm_core::emacs_core::display_host::OpeningGuiFrameToken,
    ) {
        if self.primary_frame == PrimaryFrame::Claimed(token) {
            self.primary_frame = PrimaryFrame::Awaiting;
        }
    }

    fn realize_gui_frame_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        opening_claim: Option<neovm_core::emacs_core::display_host::OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        let adopt_primary = match (self.primary_frame, opening_claim) {
            (PrimaryFrame::Claimed(active), Some(token)) if active == token => true,
            (PrimaryFrame::Awaiting, None) => true,
            _ => false,
        };
        self.realize_gui_frame_inner(request, adopt_primary)
    }

    fn finish_gui_frame_creation_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        _opening_claim: Option<neovm_core::emacs_core::display_host::OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        self.finish_gui_frame_creation(request)
    }

    fn finish_gui_frame_creation(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        // Take the queued icon before the shared borrow below. `send_render_command`
        // only needs `&self`, which cannot overlap a live `&mut` of `gui_startup`.
        let finishes = self.gui_startup.as_ref().is_some_and(|startup| {
            self.primary_frame.id() == Some(request.frame_id) && startup.publisher.is_waiting()
        });
        if !finishes {
            return Ok(());
        }
        let pending_icon = self
            .gui_startup
            .as_mut()
            .and_then(|startup| startup.pending_icon.take());
        let pending_represented_file = self
            .gui_startup
            .as_mut()
            .and_then(|startup| startup.pending_represented_file.take());
        let Some(startup) = self.gui_startup.as_ref() else {
            return Ok(());
        };
        // A font setter can request geometry before a native allocation
        // exists. Retain its target while the logical frame awaits configure.
        let size = startup.pending_request.as_ref().map_or(
            PrimaryWindowSize {
                width: request.width,
                height: request.height,
            },
            |pending| PrimaryWindowSize {
                width: pending.width,
                height: pending.height,
            },
        );
        *self
            .primary_window_size
            .lock()
            .map_err(|error| error.to_string())? = size;
        // Publish only the surviving logical frame's final native intent.
        // An abandoned raw constructor has not queued commands for a window
        // that a later constructor might otherwise inherit.
        let fullscreen_style = startup
            .pending_request
            .as_ref()
            .map_or(request.fullscreen_style, |pending| pending.fullscreen_style);
        for command in [
            WindowCommand::SetFrameWindowTitle {
                frame: FrameRef::Primary,
                title: request.title.as_utf8_str().unwrap_or("Neomacs").to_owned(),
            },
            WindowCommand::SetFrameGeometryHints {
                frame: FrameRef::Primary,
                geometry_hints: request.geometry_hints,
            },
            WindowCommand::AdoptPrimaryFrame {
                frame: FrameRef::Frame(request.frame_id.0),
            },
            WindowCommand::SetWindowFullscreen {
                frame: FrameRef::Primary,
                mode: render_fullscreen_mode(
                    request.fullscreen.unwrap_or(FrameFullscreen::Windowed),
                ),
                style: fullscreen_style,
            },
        ] {
            self.send_render_command(
                RenderCommand::Window(command),
                "failed to finalize initial GUI frame",
            )?;
        }
        if let Some(file) = pending_represented_file {
            self.send_render_command(
                RenderCommand::Window(WindowCommand::SetFrameRepresentedFile {
                    frame: FrameRef::Primary,
                    file,
                }),
                "failed to finalize initial GUI frame title bar icon",
            )?;
        }
        if let Some(icon) = pending_icon {
            self.send_render_command(
                RenderCommand::Window(WindowCommand::SetFrameWindowIcon {
                    frame: FrameRef::Primary,
                    icon,
                }),
                "failed to finalize initial GUI frame icon",
            )?;
        }
        // `position`, `appearance`, and `transparent_titlebar` are delivered
        // directly on `InitialWindowPreparation` below so the primary window
        // applies them before mapping rather than replaying post-reveal moves.
        self.last_geometry_hints
            .lock()
            .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?
            .insert(request.frame_id, request.geometry_hints);
        let override_redirect = startup
            .pending_request
            .as_ref()
            .map_or(request.override_redirect, |pending| {
                pending.override_redirect
            });
        let initial_background = request
            .background
            .or_else(|| {
                startup
                    .pending_request
                    .as_ref()
                    .and_then(|pending| pending.background)
            })
            .map(neovm_core::emacs_core::InitialFrameBackground::to_linear_color);
        startup.publisher.complete(
            neomacs_display_runtime::render_thread::InitialWindowPreparation {
                size: neomacs_display_runtime::render_thread::InitialWindowSize {
                    width: size.width,
                    height: size.height,
                },
                visibility: request.visibility.into(),
                decorated: request.decorated,
                override_redirect,
                window_identity: startup.window_identity.clone().unwrap_or_default(),
                title: Some(request.title.as_utf8_str().unwrap_or("Neomacs").to_owned()),
                position: startup.pending_position,
                geometry_hints: Some(request.geometry_hints),
                appearance: startup
                    .pending_appearance
                    .unwrap_or(neomacs_display_protocol::NativeWindowAppearance::System),
                transparent_titlebar: startup.pending_transparent_titlebar,
                background: initial_background,
            },
        )
    }

    #[cfg(target_os = "macos")]
    fn ns_resource(&self, name: &str) -> Option<String> {
        self.resources.ns_resource(name)
    }

    #[cfg(target_os = "macos")]
    fn set_ns_resource(&mut self, name: &str, value: Option<&str>) {
        self.resources.set_ns_resource(name, value);
    }

    #[cfg(target_os = "macos")]
    fn ns_hide_application(&mut self, action: neomacs_display_protocol::NsApplicationHideAction) {
        if let Err(err) = self.send_render_command(
            RenderCommand::Window(WindowCommand::NsHideApplication { action }),
            "failed to send NS application hide action",
        ) {
            tracing::warn!("{err}");
        }
    }

    #[cfg(target_os = "macos")]
    fn ns_read_file_name(
        &mut self,
        request: &neomacs_display_protocol::NsFilePanelRequest,
    ) -> Result<Option<String>, String> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::NsRunFilePanel {
                request: request.clone(),
                reply: reply_tx,
            }),
            "failed to open NS file panel",
        )?;
        reply_rx
            .recv()
            .map_err(|err| format!("failed to receive NS file panel result: {err}"))
    }

    #[cfg(target_os = "macos")]
    fn ns_show_panel(&mut self, panel: neomacs_display_protocol::NsPanelKind) {
        if let Err(err) = self.send_render_command(
            RenderCommand::Window(WindowCommand::NsShowPanel { panel }),
            "failed to show NS panel",
        ) {
            tracing::warn!("{err}");
        }
    }

    #[cfg(target_os = "macos")]
    fn ns_select_font(
        &mut self,
        font: neomacs_display_protocol::NsFontRequest,
    ) -> Result<Option<neomacs_display_protocol::NsFontChoice>, String> {
        let (reply, result) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::NsSelectFont { font, reply }),
            "failed to open the font panel",
        )?;
        result
            .recv()
            .map_err(|err| format!("failed to receive the selected font: {err}"))
    }

    #[cfg(target_os = "macos")]
    fn ns_dock(&mut self, request: neomacs_display_protocol::NsDockRequest) {
        if let Err(err) = self.send_render_command(
            RenderCommand::Window(WindowCommand::NsDock(request)),
            "failed to change the Dock icon",
        ) {
            tracing::warn!("{err}");
        }
    }

    #[cfg(target_os = "macos")]
    fn ns_perform_service(
        &mut self,
        service: &str,
        text: Option<&str>,
    ) -> Result<neomacs_display_protocol::NsServiceResult, String> {
        let (reply, result) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::NsPerformService {
                service: service.to_owned(),
                text: text.map(str::to_owned),
                reply,
            }),
            "failed to perform the service",
        )?;
        result
            .recv()
            .map_err(|err| format!("failed to receive the service's result: {err}"))
    }

    #[cfg(target_os = "macos")]
    fn ns_run_applescript(
        &mut self,
        source: &str,
    ) -> Result<neomacs_display_protocol::NsAppleScriptValue, String> {
        let (reply, result) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::NsRunAppleScript {
                source: source.to_owned(),
                reply,
            }),
            "failed to run AppleScript",
        )?;
        result
            .recv()
            .map_err(|err| format!("failed to receive the AppleScript result: {err}"))?
            .ok_or_else(|| neomacs_display_protocol::NS_APPLESCRIPT_ERROR.to_owned())
    }

    fn frame_stacking_order(&mut self) -> Result<Option<Vec<FrameId>>, String> {
        if self.display_identity.as_ref().is_some_and(|identity| {
            identity.backend() == neomacs_display_protocol::GraphicalBackend::Wayland
        }) {
            return Ok(None);
        }
        // The render thread answers only after it has made the first window,
        // which waits for Lisp.
        if self
            .gui_startup
            .as_ref()
            .is_some_and(|startup| startup.publisher.is_waiting())
        {
            return Ok(Some(Vec::new()));
        }
        /// Creating the windows queued ahead of the query is the slow part.
        const STACKING_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
        let (reply, order) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::FrameStacking(FrameStackingRequest::Query {
                reply,
            })),
            "failed to query the frame stacking order",
        )?;
        let order = order
            .recv_timeout(STACKING_REPLY_TIMEOUT)
            .map_err(|err| format!("No reply to the frame stacking query: {err}"))?;
        Ok(order.map(|ids| ids.into_iter().map(FrameId).collect()))
    }

    fn restack_frame(
        &mut self,
        frame: FrameId,
        sibling: FrameId,
        above: bool,
    ) -> Result<(), String> {
        let request = FrameStackingRequest::Restack {
            frame: self.frame_ref_for_gui_frame(frame),
            sibling: self.frame_ref_for_gui_frame(sibling),
            above,
        };
        self.send_render_command(
            RenderCommand::Window(WindowCommand::FrameStacking(request)),
            "failed to restack frames",
        )
    }

    fn raise_frame(&mut self, frame: FrameId, focus: bool) -> Result<(), String> {
        let request = FrameStackingRequest::Raise {
            frame: self.frame_ref_for_gui_frame(frame),
            focus,
        };
        self.send_render_command(
            RenderCommand::Window(WindowCommand::FrameStacking(request)),
            "failed to raise the frame",
        )
    }

    fn lower_frame(&mut self, frame: FrameId) -> Result<(), String> {
        let request = FrameStackingRequest::Lower {
            frame: self.frame_ref_for_gui_frame(frame),
        };
        self.send_render_command(
            RenderCommand::Window(WindowCommand::FrameStacking(request)),
            "failed to lower the frame",
        )
    }

    #[cfg(target_os = "macos")]
    fn ns_app_kit_version(&self) -> Option<i64> {
        Some(self.resources.ns_app_kit_version())
    }

    fn mouse_absolute_pixel_position(
        &mut self,
        frame_id: neovm_core::window::FrameId,
    ) -> Option<(i64, i64)> {
        const POINTER_REPLY_TIMEOUT: Duration = Duration::from_millis(500);
        let frame = self.frame_ref_for_gui_frame(frame_id);
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::QueryMouseAbsolutePixelPosition {
                frame,
                reply: reply_tx,
            }),
            "failed to query native absolute mouse position",
        )
        .ok()?;
        reply_rx.recv_timeout(POINTER_REPLY_TIMEOUT).ok().flatten()
    }

    fn set_mouse_absolute_pixel_position(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        x: i64,
        y: i64,
    ) -> bool {
        const POINTER_REPLY_TIMEOUT: Duration = Duration::from_millis(500);
        let frame = self.frame_ref_for_gui_frame(frame_id);
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        if self
            .send_render_command(
                RenderCommand::Window(WindowCommand::SetMouseAbsolutePixelPosition {
                    frame,
                    x,
                    y,
                    reply: reply_tx,
                }),
                "failed to warp native mouse cursor",
            )
            .is_err()
        {
            return false;
        }
        reply_rx
            .recv_timeout(POINTER_REPLY_TIMEOUT)
            .unwrap_or(false)
    }
    fn set_gui_resource_database(&mut self, resources: &str) {
        self.resources.set_database(resources);
    }

    fn set_gui_window_identity(&mut self, instance: &str, class: &str) {
        // Match GNU GTK3 (`src/xterm.c:30681`, `src/pgtkterm.c:7109`): only
        // the initial graphical display connection establishes the session's
        // `prgname` / `WM_CLASS` / Wayland `app_id`.
        if let Some(startup) = self.gui_startup.as_mut()
            && startup.window_identity.is_none()
        {
            startup.window_identity = Some(
                neomacs_display_runtime::render_thread::WindowIdentity::new(instance, class),
            );
        }
    }

    fn gui_resource(
        &self,
        query: &neovm_core::emacs_core::display_host::GuiResourceQuery,
    ) -> Option<String> {
        self.resources.query(query)
    }

    fn platform_logical_colors(&self) -> Vec<(String, (u8, u8, u8))> {
        self.resources.platform_logical_colors()
    }

    fn ns_color_list_entries(&self) -> Vec<neomacs_display_protocol::NsColorEntry> {
        self.resources.ns_color_list_entries()
    }

    fn update_system_fonts(&mut self, fonts: neovm_core::emacs_core::display_host::SystemFonts) {
        self.system_fonts = fonts;
    }

    fn system_font(
        &self,
        role: neovm_core::emacs_core::display_host::SystemFontRole,
    ) -> Option<&neovm_core::emacs_core::display_host::SystemFontName> {
        self.system_fonts.get(role)
    }

    fn supports_graphical_face_attribute(&self, attribute: GraphicalFaceAttribute) -> bool {
        neomacs_display_runtime::supports_graphical_face_attribute(attribute)
    }

    fn realize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        let adopt_primary = self.primary_frame.is_awaiting();
        self.realize_gui_frame_inner(request, adopt_primary)
    }

    fn list_font_families(
        &mut self,
        _frame_id: FrameId,
        drivers: &[neovm_core::font_driver::FontDriverKind],
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        Ok(self.frame_font_families(drivers))
    }

    fn set_clipboard_text(&mut self, text: Option<&str>) -> Result<(), String> {
        self.selection_set(
            SelectionName::clipboard(),
            text.map(|text| SelectionOfferData::text(text).map(std::sync::Arc::new))
                .transpose()
                .map_err(|err| err.to_string())?,
        )
        .map_err(|err| err.to_string())
    }

    fn clipboard_text(&mut self) -> Result<Option<SelectionValue>, String> {
        let reply = self
            .selection_get(
                SelectionName::clipboard(),
                SelectionRequest::Target(SelectionTarget::from_known(
                    neomacs_display_protocol::KnownTarget::Utf8String,
                )),
            )
            .map_err(|err| err.to_string())?;
        Ok(selection_reply_value(reply))
    }

    fn set_primary_selection_text(&mut self, text: Option<&str>) -> Result<(), String> {
        self.selection_set(
            SelectionName::primary(),
            text.map(|text| SelectionOfferData::text(text).map(std::sync::Arc::new))
                .transpose()
                .map_err(|err| err.to_string())?,
        )
        .map_err(|err| err.to_string())
    }

    fn primary_selection_text(&mut self) -> Result<Option<SelectionValue>, String> {
        let reply = self
            .selection_get(
                SelectionName::primary(),
                SelectionRequest::Target(SelectionTarget::from_known(
                    neomacs_display_protocol::KnownTarget::Utf8String,
                )),
            )
            .map_err(|err| err.to_string())?;
        Ok(selection_reply_value(reply))
    }

    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        self.selection_owner(SelectionName::primary())
            .map_err(|err| err.to_string())
    }

    fn selection_get(
        &mut self,
        selection: SelectionName,
        request: SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.await_clipboard_reply(
            ClipboardCommand::GetSelection {
                selection,
                request,
                expires_at: Instant::now() + CLIPBOARD_REPLY_TIMEOUT,
                reply: reply_tx,
            },
            reply_rx,
            "failed to read selection",
        )
    }

    fn selection_set(
        &mut self,
        selection: SelectionName,
        offer: Option<std::sync::Arc<SelectionOfferData>>,
    ) -> Result<(), SelectionError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let command = match offer {
            Some(offer) => ClipboardCommand::SetSelection {
                selection,
                offer,
                expires_at: Instant::now() + CLIPBOARD_REPLY_TIMEOUT,
                reply: reply_tx,
            },
            None => ClipboardCommand::ClearSelection {
                selection,
                expires_at: Instant::now() + CLIPBOARD_REPLY_TIMEOUT,
                reply: reply_tx,
            },
        };
        self.await_clipboard_reply(command, reply_rx, "failed to set selection")
    }

    fn selection_exists(
        &mut self,
        selection: SelectionName,
    ) -> Result<SelectionExistence, SelectionError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.await_clipboard_reply(
            ClipboardCommand::GetExistence {
                selection,
                expires_at: Instant::now() + CLIPBOARD_REPLY_TIMEOUT,
                reply: reply_tx,
            },
            reply_rx,
            "failed to query selection existence",
        )
    }

    fn selection_owner(
        &mut self,
        selection: SelectionName,
    ) -> Result<SelectionOwner, SelectionError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.await_clipboard_reply(
            ClipboardCommand::GetOwnership {
                selection,
                expires_at: Instant::now() + CLIPBOARD_REPLY_TIMEOUT,
                reply: reply_tx,
            },
            reply_rx,
            "failed to query selection ownership",
        )
    }

    fn opening_gui_frame_pending(&self) -> bool {
        self.primary_frame.is_awaiting()
    }

    fn wait_for_initial_window_ready(
        &self,
        map_timeout: std::time::Duration,
    ) -> neovm_core::emacs_core::eval::InitialWindowReadyOutcome {
        if self.primary_frame.is_awaiting_or_claimed() {
            return neovm_core::emacs_core::eval::InitialWindowReadyOutcome::Ready;
        }
        if self
            .gui_startup
            .as_ref()
            .is_some_and(|startup| startup.publisher.is_waiting())
        {
            return neovm_core::emacs_core::eval::InitialWindowReadyOutcome::Ready;
        }
        // A window the compositor has not mapped within `map_timeout` (from
        // GNU's `x-wait-for-event-timeout` / `pgtk-wait-for-event-timeout`)
        // counts as unmapped, and the resize that asked stays queued for the
        // renderer; see `wait_until_renderer_ready_once_mapped`.
        let phase = self
            .image_catalog
            .render_state()
            .wait_until_renderer_ready_once_mapped(map_timeout, std::time::Duration::from_secs(5));
        match phase {
            neomacs_display_runtime::render_thread::RendererPhase::Ready
            | neomacs_display_runtime::render_thread::RendererPhase::Exited => {
                neovm_core::emacs_core::eval::InitialWindowReadyOutcome::Ready
            }
            neomacs_display_runtime::render_thread::RendererPhase::NotStarted => {
                tracing::info!(
                    "primary window unmapped within map timeout; frame-size request stays queued"
                );
                neovm_core::emacs_core::eval::InitialWindowReadyOutcome::MapTimedOut
            }
            neomacs_display_runtime::render_thread::RendererPhase::PrimaryWindowMapped => {
                tracing::info!(
                    "primary window mapped but GPU startup exceeded readiness budget; continuing with bounded configure wait"
                );
                neovm_core::emacs_core::eval::InitialWindowReadyOutcome::ReadinessTimedOut
            }
        }
    }

    fn native_x11_window_ids(&self, frame_id: neovm_core::window::FrameId) -> Option<(u64, u64)> {
        let ids = self.native_window_ids.lock().ok()?;
        // The primary window is recorded under id 0 until the render thread
        // processes AdoptPrimaryFrame; fall back to it only for that frame.
        let entry = ids.get(&frame_id.0).or_else(|| {
            (self.primary_frame.id() == Some(frame_id))
                .then(|| ids.get(&0))
                .flatten()
        })?;
        Some((entry.window_id, entry.outer_window_id))
    }

    fn gui_frame_monitor(
        &self,
        frame_id: neovm_core::window::FrameId,
    ) -> Option<neomacs_display_protocol::monitor::MonitorId> {
        self.frame_monitors.monitor_of(frame_id.0)
    }

    fn remove_gui_child_frame(
        &mut self,
        frame_id: neovm_core::window::FrameId,
    ) -> Result<(), String> {
        tracing::info!(
            frame_id = frame_id.0,
            "child_frame_lifecycle: host_send_remove"
        );
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::RemoveChildFrame {
                frame: FrameRef::Frame(frame_id.0),
            }),
            "failed to remove GUI child frame",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn show_gui_child_frame(
        &mut self,
        frame_id: neovm_core::window::FrameId,
    ) -> Result<(), String> {
        tracing::info!(
            frame_id = frame_id.0,
            "child_frame_lifecycle: host_send_show"
        );
        self.send_render_command(
            RenderCommand::Window(WindowCommand::ShowChildFrame {
                frame: FrameRef::Frame(frame_id.0),
            }),
            "failed to show GUI child frame",
        )
    }

    fn destroy_gui_frame(&mut self, frame_id: neovm_core::window::FrameId) -> Result<(), String> {
        self.last_window_titles
            .lock()
            .map_err(|err| format!("failed to forget GUI frame title: {err}"))?
            .remove(&frame_id);
        self.last_geometry_hints
            .lock()
            .map_err(|err| format!("failed to forget GUI frame geometry hints: {err}"))?
            .remove(&frame_id);
        let frame = if self.primary_frame.id() == Some(frame_id) {
            if let Some(startup) = self.gui_startup.as_mut()
                && startup.publisher.is_waiting()
            {
                // No native window has been published. A later constructor
                // can claim the same one-shot preparation capability.
                *startup
                    .primary_frame
                    .lock()
                    .map_err(|error| error.to_string())? = None;
                startup.pending_request = None;
                startup.pending_position = None;
                startup.pending_icon = None;
                startup.pending_represented_file = None;
                startup.pending_appearance = None;
                startup.pending_transparent_titlebar = None;
                self.primary_frame = PrimaryFrame::Awaiting;
                return Ok(());
            }
            self.primary_frame = PrimaryFrame::Retired;
            FrameRef::Primary
        } else {
            FrameRef::Frame(frame_id.0)
        };
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::DestroyWindow { frame }),
            "failed to destroy GUI frame window",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn show_popup_menu(&mut self, menu: PopupMenuRequest) -> Result<(), String> {
        let frame = if self.primary_frame.id() == Some(menu.frame_id) {
            FrameRef::Primary
        } else {
            FrameRef::Frame(menu.frame_id.0)
        };
        let MenuPresentation::Toolkit(toolkit) = menu.presentation else {
            return Err("a window system cannot show a terminal's menu".to_owned());
        };
        self.send_render_command(
            RenderCommand::Ui(UiCommand::ShowPopupMenu {
                tooltips: menu.tooltips,
                request_id: menu.request_id,
                token: menu.token,
                frame,
                placement: toolkit.placement,
                items: toolkit.entries,
                title: toolkit.title,
                fg: None,
                bg: None,
            }),
            "failed to show popup menu",
        )
    }
    fn owns_native_menu_tooltips(&self) -> bool {
        true
    }

    fn show_tooltip(
        &mut self,
        frame: neovm_core::window::FrameId,
        request: neomacs_display_protocol::tooltip::TooltipRequest,
    ) -> Result<(), String> {
        let ticket = self.tooltip_client.present(request.generation);
        self.send_render_command(
            RenderCommand::Ui(UiCommand::PresentTooltip {
                ticket,
                frame: if self.primary_frame.id() == Some(frame) {
                    FrameRef::Primary
                } else {
                    FrameRef::Frame(frame.0)
                },
                request,
            }),
            "failed to show tooltip",
        )
    }

    fn hide_tooltip(&mut self) -> Result<bool, String> {
        let Some((ticket, visible)) = self.tooltip_client.dismiss() else {
            return Ok(false);
        };
        self.send_render_command_with_policy(
            RenderCommand::Ui(UiCommand::DismissTooltip { ticket }),
            "failed to hide tooltip",
            DisconnectedRenderPolicy::Ignore,
        )?;
        Ok(visible)
    }

    fn tooltip_generation(&self) -> Option<neomacs_display_protocol::tooltip::TooltipGeneration> {
        Some(self.tooltip_client.generation())
    }

    fn hide_popup_menu(
        &mut self,
        token: neomacs_display_protocol::menu::MenuToken,
    ) -> Result<(), String> {
        self.send_render_command_with_policy(
            RenderCommand::Ui(UiCommand::HidePopupMenu { token }),
            "failed to hide popup menu",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn resize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        if let Some(pending) = self.pending_primary_request_mut(request.frame_id) {
            // Resize requests carry geometry; a staged fullscreen change
            // remains part of this constructor until Lisp finalizes it.
            let fullscreen = request.fullscreen.or(pending.fullscreen);
            let fullscreen_style = if request.fullscreen.is_some() {
                request.fullscreen_style
            } else {
                pending.fullscreen_style
            };
            let background = request.background.or(pending.background);
            let hints = request.geometry_hints;
            let frame_id = request.frame_id;
            let override_redirect = pending.override_redirect;
            *pending = GuiFrameHostRequest {
                fullscreen,
                fullscreen_style,
                override_redirect,
                background,
                ..request
            };
            self.last_geometry_hints
                .lock()
                .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?
                .insert(frame_id, hints);
            return Ok(());
        }
        let frame = if self.primary_frame.id() == Some(request.frame_id) {
            FrameRef::Primary
        } else {
            FrameRef::Frame(request.frame_id.0)
        };
        tracing::debug!(
            "PrimaryWindowDisplayHost::resize_gui_frame fid=0x{:x} route=0x{:x} size={}x{}",
            request.frame_id.0,
            frame.raw_id(),
            request.width,
            request.height
        );
        self.send_render_command(
            RenderCommand::Window(WindowCommand::ResizeWindow {
                frame,
                resize_request_id: request.resize_request_id,
                width: request.width,
                height: request.height,
                geometry_hints: request.geometry_hints,
            }),
            "failed to resize GUI frame",
        )?;
        self.last_geometry_hints
            .lock()
            .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?
            .insert(request.frame_id, request.geometry_hints);
        Ok(())
    }

    fn set_gui_frame_geometry_hints(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        geometry_hints: neovm_core::window::GuiFrameGeometryHints,
    ) -> Result<(), String> {
        if let Some(request) = self.pending_primary_request_mut(frame_id) {
            request.geometry_hints = geometry_hints;
            self.last_geometry_hints
                .lock()
                .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?
                .insert(frame_id, geometry_hints);
            return Ok(());
        }
        {
            let mut cached_hints = self
                .last_geometry_hints
                .lock()
                .map_err(|err| format!("failed to cache GUI frame geometry hints: {err}"))?;
            if cached_hints
                .get(&frame_id)
                .is_some_and(|cached| *cached == geometry_hints)
            {
                return Ok(());
            }
            cached_hints.insert(frame_id, geometry_hints);
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetFrameGeometryHints {
                frame,
                geometry_hints,
            }),
            "failed to update GUI frame geometry hints",
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn set_ns_settings(
        &mut self,
        snapshot: neomacs_display_protocol::NsSettingsSnapshot,
    ) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetNsSettings(snapshot)),
            "failed to publish the NS window variables",
        )
    }

    fn set_gui_frame_fullscreen(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        fullscreen: FrameFullscreen,
        style: neomacs_display_protocol::NsFullscreenStyle,
    ) -> Result<(), String> {
        if let Some(request) = self.pending_primary_request_mut(frame_id) {
            request.fullscreen = Some(fullscreen);
            request.fullscreen_style = style;
            return Ok(());
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetWindowFullscreen {
                frame,
                mode: render_fullscreen_mode(fullscreen),
                style,
            }),
            "failed to set GUI frame fullscreen mode",
        )?;
        Ok(())
    }

    fn set_gui_frame_visibility(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        visibility: FrameVisibility,
    ) -> Result<(), String> {
        if let Some(request) = self.pending_primary_request_mut(frame_id) {
            request.visibility = visibility;
            if !visibility.is_visible() {
                return Ok(());
            }
            // The faces wrapper exposes its frame after delayed parameters;
            // raw constructors can explicitly complete preparation here too.
            let request = request.clone();
            self.finish_gui_frame_creation(request)?;
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        let visibility = visibility.into();
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetWindowVisibility { frame, visibility }),
            "failed to update GUI frame visibility",
        )
    }

    fn focus_gui_frame(
        &mut self,
        target: neovm_core::emacs_core::GuiFrameFocusTarget,
        activation: neovm_core::emacs_core::GuiFrameFocusActivation,
    ) -> Result<(), String> {
        let target = match target {
            neovm_core::emacs_core::GuiFrameFocusTarget::TopLevel(frame_id) => {
                neomacs_display_runtime::thread_comm::WindowFocusTarget::TopLevel {
                    frame: self.frame_ref_for_gui_frame(frame_id),
                }
            }
            neovm_core::emacs_core::GuiFrameFocusTarget::Child {
                root_frame,
                child_frame,
            } => neomacs_display_runtime::thread_comm::WindowFocusTarget::Child {
                root_frame: self.frame_ref_for_gui_frame(root_frame),
                child_frame: self.frame_ref_for_gui_frame(child_frame),
            },
        };
        let activation = match activation {
            neovm_core::emacs_core::GuiFrameFocusActivation::Activate
            | neovm_core::emacs_core::GuiFrameFocusActivation::ActivateNoRaise => {
                neomacs_display_runtime::thread_comm::WindowFocusActivation::ActivateNative
            }
            neovm_core::emacs_core::GuiFrameFocusActivation::KeyWindowOnly => {
                neomacs_display_runtime::thread_comm::WindowFocusActivation::KeyWindowOnly
            }
            neovm_core::emacs_core::GuiFrameFocusActivation::LogicalOnly => {
                neomacs_display_runtime::thread_comm::WindowFocusActivation::LogicalOnly
            }
        };
        self.send_render_command(
            RenderCommand::Window(WindowCommand::FocusWindow { target, activation }),
            "failed to focus GUI frame",
        )
    }

    fn attach_frame_alpha_lower_limit(
        &mut self,
        cell: std::sync::Arc<std::sync::atomic::AtomicU32>,
    ) {
        self.frame_opacity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attach_lower_limit(cell);
    }

    fn set_gui_frame_alpha(
        &mut self,
        frame: FrameId,
        alpha: [f32; 2],
        limit: f32,
    ) -> Result<(), String> {
        self.frame_opacity
            .lock()
            .map_err(|err| err.to_string())?
            .accept(frame.0, alpha, limit);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::RefreshFrameOpacity),
            "failed to refresh frame opacity",
        )
    }

    fn set_gui_frame_focus_redirects(
        &mut self,
        redirects: Vec<(FrameId, Option<FrameId>)>,
    ) -> Result<(), String> {
        self.frame_opacity
            .lock()
            .map_err(|err| err.to_string())?
            .set_redirects(
                redirects
                    .into_iter()
                    .map(|(frame, target)| (frame.0, target.map(|target| target.0)))
                    .collect(),
            );
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::RefreshFrameOpacity),
            "failed to refresh frame highlight",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn retire_gui_frame_alpha(&mut self, frame: FrameId) -> Result<(), String> {
        self.frame_opacity
            .lock()
            .map_err(|err| err.to_string())?
            .retire(frame.0);
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::RefreshFrameOpacity),
            "failed to retire frame opacity",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn set_gui_frame_position(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        placement: neomacs_display_protocol::WindowPlacement,
    ) -> Result<(), String> {
        if self.pending_primary_request_mut(frame_id).is_some()
            && let Some(startup) = self.gui_startup.as_mut()
        {
            startup.pending_position = Some(match startup.pending_position {
                Some(prev) => prev.merge(placement),
                None => placement,
            });
            return Ok(());
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetWindowPosition { frame, placement }),
            "failed to move GUI frame",
        )
    }

    fn update_native_menu_bar(
        &mut self,
        snapshot: neomacs_display_protocol::menu::NativeMenuBarSnapshot,
    ) -> Result<(), String> {
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::UpdateNativeMenuBar { snapshot }),
            "failed to update native macOS menu bar",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn update_native_tool_bar(
        &mut self,
        snapshot: neomacs_display_protocol::tool_bar::NativeToolBarSnapshot,
    ) -> Result<(), String> {
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::UpdateNativeToolBar { snapshot }),
            "failed to update native macOS tool bar",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn set_gui_frame_undecorated(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        undecorated: bool,
    ) -> Result<(), String> {
        if let Some(request) = self.pending_primary_request_mut(frame_id) {
            request.decorated = !undecorated;
            return Ok(());
        }
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetWindowDecorations {
                frame: self.frame_ref_for_gui_frame(frame_id),
                decorated: !undecorated,
            }),
            "failed to update GUI frame decorations",
        )
    }

    fn set_gui_frame_appearance(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        appearance: neomacs_display_protocol::NativeWindowAppearance,
    ) -> Result<(), String> {
        if self.pending_primary_request_mut(frame_id).is_some()
            && let Some(startup) = self.gui_startup.as_mut()
        {
            startup.pending_appearance = Some(appearance);
            return Ok(());
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetFrameAppearance { frame, appearance }),
            "failed to update GUI frame appearance",
        )
    }

    fn set_gui_frame_transparent_titlebar(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        transparent: bool,
    ) -> Result<(), String> {
        if self.pending_primary_request_mut(frame_id).is_some()
            && let Some(startup) = self.gui_startup.as_mut()
        {
            startup.pending_transparent_titlebar = Some(transparent);
            return Ok(());
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetFrameTransparentTitlebar {
                frame,
                transparent,
            }),
            "failed to update GUI frame transparent titlebar",
        )
    }

    fn set_gui_frame_pointer_visible(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        visible: bool,
    ) -> Result<(), String> {
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::SetFramePointerVisible { frame, visible }),
            "failed to update GUI frame pointer visibility",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn ring_gui_bell(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        style: neomacs_display_protocol::bell::BellStyle,
    ) -> Result<(), String> {
        // `Beep` returns when the sound ends. As in GNU, Lisp waits for it.
        #[cfg(windows)]
        if style == neomacs_display_protocol::bell::BellStyle::Audible {
            return tty_output::ring_bell(style)
                .map_err(|error| format!("failed to ring the bell: {error}"));
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command_with_policy(
            RenderCommand::Window(WindowCommand::RingBell { frame, style }),
            "failed to ring the bell",
            DisconnectedRenderPolicy::Ignore,
        )
    }

    fn set_gui_frame_title(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        title: LispString,
        file: TitleBarFile,
    ) -> Result<(), String> {
        let mut cached_titles = self
            .last_window_titles
            .lock()
            .map_err(|err| format!("failed to cache GUI frame title: {err}"))?;
        if cached_titles
            .get(&frame_id)
            .is_some_and(|cached| cached == &title)
        {
            return Ok(());
        }
        cached_titles.insert(frame_id, title.clone());
        drop(cached_titles);

        let file = match file {
            TitleBarFile::Unchanged => None,
            TitleBarFile::Show(file) => Some(
                file.as_ref()
                    .and_then(|file| file.as_utf8_str())
                    .unwrap_or_default()
                    .to_owned(),
            ),
        };
        if let Some(request) = self.pending_primary_request_mut(frame_id) {
            request.title = title;
            if let (Some(file), Some(startup)) = (file, self.gui_startup.as_mut()) {
                startup.pending_represented_file = Some(file);
            }
            return Ok(());
        }
        let title_string = title.as_utf8_str().unwrap_or("Neomacs").to_owned();
        let frame = if self.primary_frame.id() == Some(frame_id) {
            FrameRef::Primary
        } else {
            FrameRef::Frame(frame_id.0)
        };
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetFrameWindowTitle {
                frame,
                title: title_string,
            }),
            "failed to update GUI frame title",
        )?;
        if let Some(file) = file {
            self.send_render_command(
                RenderCommand::Window(WindowCommand::SetFrameRepresentedFile { frame, file }),
                "failed to update GUI frame title bar icon",
            )?;
        }
        Ok(())
    }

    fn set_gui_frame_icon(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        icon: FrameIconRequest,
    ) -> Result<(), String> {
        let command = std::cfg_select! {
            windows => {
                PlatformHostState::resolve_windows_icon_command(icon)?
            }
            _ => {
                PlatformHostState::resolve_non_windows_icon_command(icon, |path| {
                    self.image_catalog.resolve_icon_file(path)
                })
            }
        };
        let Some(command) = command else {
            return Ok(());
        };
        let queue_pending = self.gui_startup.as_ref().is_some_and(|startup| {
            self.primary_frame.id() == Some(frame_id) && startup.publisher.is_waiting()
        });
        if queue_pending {
            if let Some(startup) = self.gui_startup.as_mut() {
                startup.pending_icon = Some(command);
            }
            return Ok(());
        }
        let frame = self.frame_ref_for_gui_frame(frame_id);
        self.send_render_command(
            RenderCommand::Window(WindowCommand::SetFrameWindowIcon {
                frame,
                icon: command,
            }),
            "failed to update GUI frame icon",
        )
    }

    fn current_primary_window_size(&self) -> Option<GuiFrameHostSize> {
        if !self.primary_frame.is_awaiting() {
            return None;
        }
        let state = read_primary_window_size(&self.primary_window_size);
        Some(GuiFrameHostSize {
            width: state.width,
            height: state.height,
        })
    }

    fn set_visual_config(&mut self, config: VisualConfig) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Config(ConfigCommand::SetVisualConfig(config)),
            "failed to set visual configuration",
        )
    }

    fn set_scroll_indicators(&mut self, enabled: bool) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Config(ConfigCommand::SetScrollIndicators { enabled }),
            "failed to set scroll indicators",
        )
    }

    fn set_extra_spacing(&mut self, line_spacing: f32, letter_spacing: f32) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Config(ConfigCommand::SetExtraSpacing {
                line_spacing,
                letter_spacing,
            }),
            "failed to set extra spacing",
        )
    }

    fn set_ns_confirm_quit(&mut self, enabled: bool) {
        self.platform.set_ns_confirm_quit(enabled);
    }

    fn set_modifier_policy(
        &mut self,
        policy: neomacs_display_protocol::ModifierPolicy,
    ) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Config(ConfigCommand::SetModifierPolicy(policy)),
            "failed to set the NS modifier policy",
        )
    }

    fn synchronize_symbol_font_policy(
        &mut self,
        use_primary_font: bool,
        char_script_table: Option<Value>,
    ) {
        // The same GNU symbol-reuse rule the layout engine's font service
        // applies; this host's service is the evaluator-path counterpart and
        // has no other source for the policy.
        let _ = self
            .synchronized_font_metrics()
            .synchronize_symbol_font_policy(use_primary_font, char_script_table);
    }

    fn resolve_font_for_char(
        &mut self,
        request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        self.resolve_font_for_char_query(neovm_core::emacs_core::eval::CharFontQuery::from_request(
            &request,
        ))
    }

    fn synchronize_symbol_font_policy_ranges(
        &mut self,
        policy: neovm_core::emacs_core::eval::SymbolFontPolicyInputs,
    ) {
        self.synchronized_font_metrics()
            .synchronize_symbol_font_policy_ranges(
                policy.use_primary_font,
                policy.char_script_table_identity,
                policy.char_script_table_generation,
                policy.symbol_ranges,
            );
    }

    fn resolve_font_for_char_query(
        &mut self,
        query: neovm_core::emacs_core::eval::CharFontQuery,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        // cosmic-text/fontdb consume Unicode scalar values. Keep the full
        // Emacs character in the protocol and reject unsupported raw-byte or
        // non-Unicode codes only at this explicit backend boundary.
        let Some(character) = query.character.as_rust_char() else {
            return Ok(None);
        };
        let requested_family = query.family.as_deref().unwrap_or("Monospace");
        let requested_foundry = query.foundry.as_deref();
        let requested_weight = query.weight.unwrap_or(FontWeight::NORMAL).css_weight();
        let requested_slant = query.slant.unwrap_or(neovm_core::face::FontSlant::Normal);
        let requested_width = query.width.unwrap_or(neovm_core::face::FontWidth::Normal);
        let requested_italic = requested_slant.is_italic();
        let font_size = self
            .font_sizing
            .font_size_px_for_face_height(query.height.as_ref());
        // Bind scale and rescale rules for this query only so neither can leak
        // into later host calls (`open-font`, `resolve_font_for_spec`, etc.).
        let selected = self.synchronized_font_metrics().with_query_context(
            query.device_scale,
            std::sync::Arc::clone(&query.rescale_rules),
            |metrics| {
                metrics.select_font_for_realized_face_char(
                    character,
                    neomacs_layout_engine::font::metrics::selection_for_realized_fontset(
                        requested_family,
                        requested_weight,
                        requested_italic,
                        font_size,
                        query.frame_id.0,
                        query.realized_face_id,
                        query.realized_face_epoch,
                        query.frame_font,
                    )
                    .with_foundry(requested_foundry)
                    .with_fontset_name(query.fontset.as_deref())
                    .with_preferred_charset(query.preferred_charset)
                    .with_slant(requested_slant)
                    .with_width(requested_width),
                )
            },
        );
        tracing::debug!(
            target: "neomacs::font_at",
            character = query.character.code(),
            requested_family,
            requested_weight,
            requested_italic,
            font_size,
            request_query = ?query,
            selected = ?selected,
            "display host resolved font-at request"
        );
        Ok(selected.map(|font| {
            let glyph_code = font.glyph_code;
            ResolvedFontMatch {
                glyph_code,
                font: core_opened_font_from_selection(font, |file, face_index| {
                    self.font_otf_capability(file, face_index).ok().flatten()
                }),
            }
        }))
    }

    fn resolve_frame_font(
        &mut self,
        frame_id: FrameId,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        request: FrameFontRequest,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        self.resolve_frame_font_query(neovm_core::emacs_core::eval::FrameFontQuery::from_request(
            frame_id,
            device_scale,
            &request,
        ))
    }

    fn resolve_frame_font_query(
        &mut self,
        query: neovm_core::emacs_core::eval::FrameFontQuery,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        // Every frame in this host shares one frontend/display connection.
        // Its logical point policy is therefore shared just like GNU's
        // display-level FRAME_RES; backing/device scale remains frame-local
        // and is applied later by the renderer.
        let font_sizing = self.font_sizing;
        let frame_id = query.frame_id;
        let requested_family = query.family.as_deref().unwrap_or("Monospace");
        let requested_weight = query.weight.unwrap_or(FontWeight::NORMAL).css_weight();
        let requested_slant = query.slant.unwrap_or(neovm_core::face::FontSlant::Normal);
        let requested_width = query.width.unwrap_or(neovm_core::face::FontWidth::Normal);
        let foundry = query.foundry.as_deref();
        let selected = match query.selection {
            FrameFontSelection::FontSpecification => {
                let Some(opening) =
                    font_sizing.font_specification_opening(query.size, query.frame_fontsize)
                else {
                    return Ok(None);
                };
                self.synchronized_font_metrics().with_query_context(
                    query.device_scale,
                    std::sync::Arc::clone(&query.rescale_rules),
                    |metrics| {
                        let entity_query =
                            neomacs_layout_engine::font::resolver::FontEntityQuery::new(
                                neomacs_layout_engine::font_backend::FontFamilyName::new(
                                    requested_family,
                                ),
                            )
                            .with_selection(
                                neovm_core::emacs_core::eval::FontSpecSelection::OpenBySpec,
                            )
                            .with_weight(requested_weight)
                            .with_slant(requested_slant)
                            .with_width(requested_width);
                        match opening {
                            FrameFontOpening::DriverChosen(size) => {
                                let entity = metrics.resolve_font_entity(&entity_query)?;
                                let opened = metrics.query_opening(
                                    &entity.matched,
                                    OpeningPx::DriverChosen(size),
                                )?;
                                metrics.open_platform_match_font_opened(
                                    &entity.matched,
                                    opened.render.get(),
                                )
                            }
                            FrameFontOpening::Sized(font_size) => {
                                let entity_query = entity_query
                                    .with_selection_size(metrics.selection_size(font_size.get()));
                                let entity = metrics.resolve_font_entity(&entity_query)?;
                                metrics.open_platform_match_font(
                                    &entity.matched,
                                    (font_size.get().round() as u32).max(1),
                                )
                            }
                        }
                    },
                )
            }
            FrameFontSelection::FacePreferences => {
                let Some(font_size) = font_sizing.font_size_px_for_request(query.size) else {
                    return Ok(None);
                };
                let pixel_size = (font_size.get().round() as u32).max(1);
                self.synchronized_font_metrics().with_query_context(
                    query.device_scale,
                    std::sync::Arc::clone(&query.rescale_rules),
                    |metrics| {
                        metrics.open_face_font(
                            requested_family,
                            foundry,
                            requested_weight,
                            requested_slant,
                            requested_width,
                            pixel_size,
                        )
                    },
                )
            }
        };
        let Some(font) = selected else {
            return Ok(None);
        };
        let height_tenths =
            font_sizing.face_height_tenths_for_layout_pixels(font.metrics.pixel_size.max(1));
        tracing::debug!(
            frame_id = frame_id.0,
            requested_size = ?query.size,
            realized_pixel_size = font.metrics.pixel_size,
            height_tenths,
            "resolved frame-local font geometry"
        );
        Ok(Some(ResolvedFrameFont {
            height_tenths,
            font: core_opened_font_from_selection(font, |file, face_index| {
                self.font_otf_capability(file, face_index).ok().flatten()
            }),
        }))
    }

    fn clear_face_cache(&mut self, thoroughly: bool) {
        if let Some(metrics) = self.font_metrics.as_mut() {
            metrics.clear_face_cache(thoroughly);
        }
    }

    fn resolve_font_for_spec(
        &mut self,
        request: FontSpecResolveRequest,
    ) -> Result<Option<ResolvedFontSpecMatch>, String> {
        let query = font_entity_query(&request);
        let entity = self.synchronized_font_metrics().with_query_context(
            neomacs_display_protocol::geometry::DeviceScale::ONE,
            std::sync::Arc::new(Default::default()),
            |metrics| metrics.resolve_font_entity(&query),
        );
        Ok(entity.map(|entity| core_font_entity_match(&mut self.font_entities, entity)))
    }

    fn list_fonts_for_spec(
        &mut self,
        request: neovm_core::emacs_core::eval::FontSpecListQuery,
        prefer: Option<neovm_core::emacs_core::eval::FontSpecListQuery>,
        maximum: Option<usize>,
        filter: Option<&mut neovm_core::emacs_core::eval::FontListFilter<'_>>,
    ) -> Result<
        Vec<neovm_core::emacs_core::eval::ListedFontEntity>,
        neovm_core::emacs_core::eval::FontListError,
    > {
        use neomacs_layout_engine::font::resolver::FontEntityListConstraints;
        if maximum == Some(0) {
            return Ok(Vec::new());
        }
        let Some(query) = font_listing_entity_query(&request.specification) else {
            return Ok(Vec::new());
        };
        let constraints =
            |query: &neovm_core::emacs_core::eval::FontSpecListQuery| FontEntityListConstraints {
                driver: query.specification.driver,
                foundry: query
                    .foundry
                    .as_ref()
                    .and_then(LispString::as_utf8_str)
                    .map(str::to_owned),
                adstyle: query
                    .adstyle
                    .as_ref()
                    .and_then(LispString::as_utf8_str)
                    .map(str::to_owned),
                pixel_size: query
                    .size
                    .map(|size| font_listing_pixel_size(self.font_sizing, size)),
                spacing: query.spacing,
                average_width: query.average_width,
            };
        let primary = constraints(&request);
        let preferred = prefer
            .as_ref()
            .map(|query| (font_entity_query(&query.specification), constraints(query)));
        let _ = self.synchronized_font_metrics();
        let Some(service) = self.font_metrics.as_ref() else {
            return Ok(Vec::new());
        };
        core_visit_listed_font_entities(
            service,
            &mut self.font_entities,
            &query,
            &primary,
            preferred
                .as_ref()
                .map(|(query, constraints)| (query, constraints)),
            maximum,
            filter,
        )
    }

    fn font_character_coverage(
        &mut self,
        request: FontCoverageRequest,
    ) -> Result<FontCoverage, String> {
        let Some(ch) = request.character.as_rust_char() else {
            return Ok(FontCoverage::Absent);
        };
        let coverage = match request.target {
            FontCoverageTarget::Entity(handle) => {
                let Some(font) = self.font_entity(handle) else {
                    return Ok(FontCoverage::NeedsOpening);
                };
                self.synchronized_font_metrics()
                    .font_has_char_in_match(&font, ch)
            }
            FontCoverageTarget::Opened(identity) => self
                .synchronized_font_metrics()
                .font_has_char_in_identity(&identity, ch),
        };
        Ok(match coverage {
            Some(true) => FontCoverage::Present,
            Some(false) => FontCoverage::Absent,
            None => FontCoverage::NeedsOpening,
        })
    }

    fn font_glyph_metrics(
        &mut self,
        request: FontGlyphMetricsRequest,
    ) -> Result<Vec<Option<FontGlyphMetricsRepr>>, String> {
        let characters: Vec<_> = request.characters.iter().map(|ch| ch.code()).collect();
        let metrics = self
            .synchronized_font_metrics()
            .font_glyph_metrics_in_identity(
                &request.identity,
                request.pixel_size.get() as f32,
                &characters,
            )?;
        Ok(metrics
            .into_iter()
            .map(|metrics| {
                metrics.map(|metrics| {
                    let extents = metrics.extents;
                    FontGlyphMetricsRepr {
                        code: metrics.code,
                        width: extents.advance_px.round() as i64,
                        lbearing: extents.lbearing_px.round() as i64,
                        rbearing: extents.rbearing_px.round() as i64,
                        ascent: extents.ascent_px.round() as i64,
                        descent: extents.descent_px.round() as i64,
                    }
                })
            })
            .collect())
    }

    fn font_opening_pixel_size(
        &mut self,
        size: neovm_core::emacs_core::eval::FontOpeningSize,
    ) -> Result<Option<u32>, String> {
        Ok(Some(match self.font_sizing.font_opening_size(size) {
            OpeningPx::Exact(pixels) => pixels.get(),
            // GNU `font_pixel_size` returns POINT_TO_PIXEL's 0 unchanged.
            OpeningPx::DriverChosen(_) => 0,
        }))
    }

    fn probe_font_px_metrics(
        &mut self,
        file: &str,
        face_index: u32,
        pixel_size: u32,
        wght: Option<f32>,
    ) -> Result<Option<neovm_core::emacs_core::eval::FontPxProbeResult>, String> {
        let metrics = self
            .synchronized_font_metrics()
            .probe_font_px_metrics(file, face_index, pixel_size, wght);
        if let Some(metrics) = metrics {
            self.synchronized_font_metrics()
                .observe_opened_font_metrics(metrics.ascent, metrics.descent);
        }
        Ok(metrics.map(core_font_px_metrics))
    }

    fn open_font_entity(
        &mut self,
        request: neovm_core::emacs_core::eval::FontOpenEntityRequest,
    ) -> Result<Option<neovm_core::emacs_core::eval::OpenedFontEntity>, String> {
        let Some(handle) = request.handle else {
            return Ok(None);
        };
        let Some(matched) = self.font_entity(handle) else {
            return Ok(None);
        };
        let opening = self.font_sizing.font_opening_size(request.size);
        let Some(opening) = self
            .synchronized_font_metrics()
            .query_opening(&matched, opening)
        else {
            return Ok(None);
        };
        let pixel_size = opening.render.get();
        let reported_size = request.reported_size.unwrap_or(i64::from(pixel_size));
        let Some(selected) = self
            .synchronized_font_metrics()
            .open_platform_match_font_opened(&matched, pixel_size)
        else {
            return Ok(None);
        };
        let driver_pixel_size = opening.reported_for_strike(selected.metrics.pixel_size);
        let capability = selected
            .resolved
            .identity
            .file_path
            .as_deref()
            .and_then(|file| {
                self.font_otf_capability(file, selected.resolved.identity.file_face_index())
                    .ok()
                    .flatten()
            });
        Ok(Some(neovm_core::emacs_core::eval::OpenedFontEntity {
            font: core_opened_font_from_selection(selected, |_, _| capability.clone()),
            driver_pixel_size,
            reported_size,
            spacing: matched.metadata.spacing,
        }))
    }

    fn font_open_point_pixels(&mut self, points: f64) -> Result<Option<i64>, String> {
        Ok(self.font_sizing.open_font_point_pixels(points))
    }

    fn probe_font_entity_metrics(
        &mut self,
        request: FontEntityMetricsRequest,
    ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
        let opening = self.font_sizing.font_opening_size(request.size);
        let fallback_weight = request.weight.map(|weight| weight.css_weight());
        if let Some(matched) = request.handle.and_then(|handle| self.font_entity(handle)) {
            let Some(query_opening) = self
                .synchronized_font_metrics()
                .query_opening(&matched, opening)
            else {
                return Ok(None);
            };
            // A handle whose exact face cannot be opened falls back to the
            // query below, as before.
            if let Some(metrics) = self
                .synchronized_font_metrics()
                .open_platform_entity_metrics(&matched, query_opening.render.get(), fallback_weight)
            {
                let file = matched.file_path().map(LispString::from_utf8);
                let capability = if matched.identity.backend.has_otf_capability() {
                    match &matched.asset {
                        neomacs_display_protocol::font::FontOutlineAsset::File(file) => self
                            .font_otf_capability(file.path(), file.face_index())
                            .ok()
                            .flatten(),
                        asset => font_otf_capability_for_asset(asset),
                    }
                } else {
                    None
                };
                return Ok(Some(ResolvedFontEntityMetrics {
                    driver_pixel_size: query_opening.reported_for_strike(metrics.pixel_size),
                    metrics: core_font_px_metrics(metrics),
                    file,
                    capability,
                }));
            }
        }

        let family = request
            .family
            .as_ref()
            .and_then(LispString::as_utf8_str)
            .and_then(neomacs_layout_engine::font_backend::FontFamilyName::new);
        let mut query = neomacs_layout_engine::font::resolver::FontEntityQuery::new(family);
        if let Some(registry) = request.registry.as_ref().and_then(LispString::as_utf8_str) {
            query = query.with_registry(registry);
        }
        if let Some(postscript_name) = request
            .postscript_name
            .as_ref()
            .and_then(LispString::as_utf8_str)
        {
            query = query.with_postscript_name(postscript_name);
        }
        if let Some(weight) = fallback_weight {
            query = query.with_weight(weight);
        }
        if let Some(slant) = request.slant {
            query = query.with_slant(slant);
        }
        if let Some(width) = request.width {
            query = query.with_width(width);
        }

        let resolved_size = self
            .synchronized_font_metrics()
            .resolve_font_entity(&query)
            .map(|entity| {
                self.synchronized_font_metrics()
                    .query_opening(&entity.matched, opening)
            });
        if let Some(Some(query_opening)) = resolved_size
            && let Some(opened) = self
                .synchronized_font_metrics()
                .open_font_entity(&query, query_opening.render.get())
        {
            let file = opened.entity.matched.file_path().map(LispString::from_utf8);
            let capability = if opened.entity.matched.identity.backend.has_otf_capability() {
                match &opened.entity.matched.asset {
                    neomacs_display_protocol::font::FontOutlineAsset::File(file) => self
                        .font_otf_capability(file.path(), file.face_index())
                        .ok()
                        .flatten(),
                    asset => font_otf_capability_for_asset(asset),
                }
            } else {
                None
            };
            return Ok(Some(ResolvedFontEntityMetrics {
                driver_pixel_size: query_opening.reported_for_strike(opened.metrics.pixel_size),
                metrics: core_font_px_metrics(opened.metrics),
                file,
                capability,
            }));
        }

        // Compatibility fallback for callers that only have a standalone
        // font file. Native entities must take the path above so a collection
        // face or named variation is not silently reopened as face zero.
        let Some(file) = request.file.as_ref().and_then(LispString::as_utf8_str) else {
            return Ok(None);
        };
        // A bare file has no native driver to choose a size, so GNU's generic
        // `font_open_entity` retry rule decides.
        let file_opening = match opening {
            OpeningPx::Exact(pixels) => Some(QueryOpening::exact(pixels)),
            OpeningPx::DriverChosen(requested) => {
                QueryOpening::driver_chosen(DriverChosenOpen::retry_to_first_usable(requested))
            }
        };
        let Some(file_opening) = file_opening else {
            return Ok(None);
        };
        let Some(metrics) = self.synchronized_font_metrics().probe_file_entity_metrics(
            file,
            file_opening.render.get(),
            fallback_weight,
        ) else {
            return Ok(None);
        };
        let capability = self.font_otf_capability(file, 0).ok().flatten();
        Ok(Some(ResolvedFontEntityMetrics {
            driver_pixel_size: file_opening.reported_for_strike(metrics.pixel_size),
            metrics: core_font_px_metrics(metrics),
            file: request.file,
            capability,
        }))
    }

    fn clear_font_cache(&mut self) {
        if let Some(metrics) = self.font_metrics.as_mut() {
            metrics.clear_font_cache_and_refresh_catalog();
        }
    }

    fn font_otf_capability(
        &mut self,
        file: &str,
        face_index: u32,
    ) -> Result<Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>>, String>
    {
        Ok(self
            .synchronized_font_metrics()
            .core_otf_capability_for_file(file, face_index))
    }

    fn resolve_image_sync(
        &self,
        request: &ImageResolveRequest,
        limit: ImageSizeLimit,
        timeout: std::time::Duration,
    ) -> neovm_core::emacs_core::image_catalog::ImageSyncResolution {
        self.image_catalog
            .resolve_sync_within(request, limit, timeout)
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(&*self.image_catalog)
    }

    fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
        Some(self.image_catalog.clone())
    }

    fn reconcile_image_catalog_for_media_rebuild(
        &self,
        event: neovm_core::emacs_core::image_catalog::ImageStateEvent,
    ) {
        self.image_catalog.reconcile_renderer_state(event);
    }

    fn request_video(&self, request: VideoResolveRequest) -> Result<Option<ResolvedVideo>, String> {
        self.video
            .request_video(request, |cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn create_video(&self, request: VideoOpenRequest) -> Result<VideoId, String> {
        self.video
            .create_video(request, |cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn control_video(&self, id: VideoId, action: PlaybackAction) -> Result<(), String> {
        self.video
            .control_video(id, action, |cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn destroy_video(&self, id: VideoId) -> Result<(), String> {
        self.video
            .destroy_video(id, |cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn video_diagnostics(&self) -> Result<neomacs_video_model::VideoDiagnostics, String> {
        self.video
            .video_diagnostics(|cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn capture_display_debug_state(&self) -> Result<String, String> {
        let (reply, received) = crossbeam_channel::bounded(1);
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::CaptureDisplayDebugState { reply }),
            "failed to request display debug state",
        )?;
        let snapshots = received
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| format!("display debug state reply failed: {error}"))?;
        serde_json::to_string(&snapshots)
            .map_err(|error| format!("display debug state JSON encode failed: {error}"))
    }

    fn begin_video_measurement_epoch(
        &self,
    ) -> Result<neomacs_video_model::VideoDiagnostics, String> {
        self.video
            .begin_video_measurement_epoch(|cmd, ctx| self.send_render_command(cmd, ctx))
    }

    fn request_webkit(
        &self,
        request: WebKitResolveRequest,
    ) -> Result<Option<ResolvedWebKit>, String> {
        {
            let cache = match self.resolved_webkits.lock() {
                Ok(cache) => cache,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(webkit) = cache.get(&request).cloned() {
                return Ok(Some(webkit));
            }
        }

        let webview_id = next_host_webkit_id();

        let navigation = match &request.source {
            WebKitResolveSource::Uri(uri) => NavigationTarget::Uri(
                uri.as_utf8_str()
                    .ok_or_else(|| "WebView URI is not valid UTF-8".to_owned())?
                    .to_owned(),
            ),
            WebKitResolveSource::File(path) => NavigationTarget::File(std::path::PathBuf::from(
                path.as_utf8_str()
                    .ok_or_else(|| "WebView file path is not valid UTF-8".to_owned())?,
            )),
        };
        let mut create = webview_create(webview_id, request.width, request.height);
        create.initial_navigation = Some(navigation);
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Create(create))),
            "failed to queue WebView create",
        )?;

        let resolved = ResolvedWebKit { webview_id };
        match self.resolved_webkits.lock() {
            Ok(mut cache) => {
                cache.insert(request, resolved.clone());
            }
            Err(poisoned) => {
                let mut cache = poisoned.into_inner();
                cache.insert(request, resolved.clone());
            }
        }
        Ok(Some(resolved))
    }

    fn request_surface(
        &self,
        request: SurfaceResolveRequest,
    ) -> Result<Option<ResolvedSurface>, String> {
        {
            let cache = match self.resolved_surfaces.lock() {
                Ok(cache) => cache,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(resolved) = cache.get(&request) {
                return Ok(resolved);
            }
        }

        let uniforms: Vec<SurfaceUniformInit> = request
            .uniforms
            .iter()
            .map(|(name, bits, components)| SurfaceUniformInit {
                name: name.clone(),
                value: [
                    f32::from_bits(bits[0]),
                    f32::from_bits(bits[1]),
                    f32::from_bits(bits[2]),
                    f32::from_bits(bits[3]),
                ],
                components: *components,
            })
            .collect();
        // Redisplay cannot signal: a WGSL failure logs once and memoizes as
        // unresolved (the spec renders nothing, like a broken image).
        let names: Vec<(String, u8)> = uniforms
            .iter()
            .map(|u| (u.name.clone(), u.components))
            .collect();
        let resolved = match validate_surface_shader(request.language, &request.source, &names) {
            Ok(_) => {
                let surface_id = next_host_surface_id();
                self.send_render_command(
                    RenderCommand::Asset(AssetCommand::SurfaceCreate {
                        id: surface_id,
                        source: SurfaceSource::Shader {
                            language: renderer_shader_language(request.language),
                            source: request.source.clone(),
                            uniforms,
                            channel0: renderer_channel_source(request.channel0),
                        },
                        width: request.width,
                        height: request.height,
                        animate: request.animate,
                        fps: request.fps,
                        // Safe to evict under media-budget pressure: the
                        // declarative resolver re-runs on every redisplay
                        // walk of a visible spec, so an evicted-but-visible
                        // surface is recreated on the next walk (same
                        // argument as the memo's own FIFO eviction below) —
                        // the user sees at most a one-frame re-resolve, never
                        // a permanently blank quad.
                        recreatable: true,
                    }),
                    "failed to queue declarative surface create",
                )?;
                Some(ResolvedSurface { surface_id })
            }
            Err(err) => {
                tracing::warn!("declarative surface spec rejected: {err}");
                None
            }
        };

        let evicted_surface_id = match self.resolved_surfaces.lock() {
            Ok(mut cache) => cache.insert(request, resolved.clone()),
            Err(poisoned) => poisoned.into_inner().insert(request, resolved.clone()),
        };
        if let Some(id) = evicted_surface_id {
            // The memo hit its FIFO cap: free the evicted entry's GPU
            // objects. If that spec is still displayed somewhere, the next
            // redisplay walk re-resolves (and re-creates) it, so eviction is
            // never observable — only a one-off re-resolve cost.
            self.send_render_command(
                RenderCommand::Asset(AssetCommand::SurfaceFree { id }),
                "failed to queue evicted declarative surface free",
            )?;
        }
        Ok(resolved)
    }

    fn create_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Create(
                webview_create(id, width, height),
            ))),
            "failed to queue WebView xwidget create",
        )
    }

    fn load_webkit_xwidget_uri(&self, id: WebViewId, uri: LispString) -> Result<(), String> {
        let url = String::from_utf8_lossy(uri.as_bytes()).into_owned();
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Navigate {
                id,
                target: NavigationTarget::Uri(url),
            })),
            "failed to queue WebView xwidget navigation",
        )
    }

    fn load_webkit_xwidget_html(
        &self,
        id: WebViewId,
        html: LispString,
        base_uri: LispString,
    ) -> Result<(), String> {
        let contents = String::from_utf8_lossy(html.as_bytes()).into_owned();
        let base_uri = String::from_utf8_lossy(base_uri.as_bytes()).into_owned();
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Navigate {
                id,
                target: NavigationTarget::Html {
                    contents,
                    base_uri: Some(base_uri),
                },
            })),
            "failed to queue WebView xwidget HTML load",
        )
    }

    fn goto_webkit_xwidget_history(
        &self,
        id: WebViewId,
        nav: neovm_core::emacs_core::eval::xwidget_host::WebkitHistoryNav,
    ) -> Result<(), String> {
        let action = match nav {
            neovm_core::emacs_core::eval::xwidget_host::WebkitHistoryNav::Reload => {
                HistoryAction::Reload
            }
            neovm_core::emacs_core::eval::xwidget_host::WebkitHistoryNav::Relative(rel_pos) => {
                HistoryAction::GoToRelative(rel_pos)
            }
        };
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::History {
                id,
                action,
            })),
            "failed to queue WebView xwidget history navigation",
        )
    }

    fn zoom_webkit_xwidget(
        &self,
        id: WebViewId,
        delta: neovm_core::emacs_core::eval::xwidget_host::XwidgetZoomDelta,
    ) -> Result<(), String> {
        let Some(delta) = ZoomDelta::new(delta.get()) else {
            return Ok(());
        };
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::AdjustZoom {
                id,
                delta,
            })),
            "failed to queue WebView xwidget zoom",
        )
    }

    fn stop_webkit_xwidget_loading(&self, id: WebViewId) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::StopLoading { id })),
            "failed to queue WebView xwidget stop loading",
        )
    }

    fn find_webkit_xwidget(
        &self,
        id: WebViewId,
        action: neovm_core::emacs_core::eval::xwidget_host::XwidgetFindAction,
    ) -> Result<(), String> {
        let action = match action {
            neovm_core::emacs_core::eval::xwidget_host::XwidgetFindAction::Search {
                query,
                case_insensitive,
                backwards,
                wrap_around,
            } => {
                let mut options = WebFindOptions::empty();
                if case_insensitive {
                    options |= WebFindOptions::CASE_INSENSITIVE;
                }
                if backwards {
                    options |= WebFindOptions::BACKWARDS;
                }
                if wrap_around {
                    options |= WebFindOptions::WRAP_AROUND;
                }
                FindAction::Search { query, options }
            }
            neovm_core::emacs_core::eval::xwidget_host::XwidgetFindAction::Next => FindAction::Next,
            neovm_core::emacs_core::eval::xwidget_host::XwidgetFindAction::Previous => {
                FindAction::Previous
            }
            neovm_core::emacs_core::eval::xwidget_host::XwidgetFindAction::Finish => {
                FindAction::Finish
            }
        };
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Find { id, action })),
            "failed to queue WebView xwidget search",
        )
    }

    fn set_webkit_xwidget_cookie_storage_file(
        &self,
        id: WebViewId,
        file: LispString,
    ) -> Result<(), String> {
        let path = std::path::PathBuf::from(String::from_utf8_lossy(file.as_bytes()).into_owned());
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(
                WebViewCommand::SetCookieStorageFile { id, path },
            )),
            "failed to queue WebView xwidget cookie storage file",
        )
    }

    fn perform_xwidget_lispy_event(
        &self,
        id: WebViewId,
        key: neovm_core::emacs_core::eval::xwidget_host::XwidgetSyntheticKey,
    ) -> Result<(), String> {
        let mut modifiers = WebViewModifiers::empty();
        if key.shift {
            modifiers |= WebViewModifiers::SHIFT;
        }
        if key.control {
            modifiers |= WebViewModifiers::CONTROL;
        }
        if key.alt {
            modifiers |= WebViewModifiers::ALT;
        }
        if key.meta {
            modifiers |= WebViewModifiers::META;
        }
        if key.super_key {
            modifiers |= WebViewModifiers::SUPER;
        }
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::SyntheticKeyPress {
                id,
                key: SyntheticKeyPress {
                    key_value: key.key_value,
                    modifiers,
                },
            })),
            "failed to queue WebView xwidget lispy event",
        )
    }

    fn execute_webkit_xwidget_script(
        &self,
        id: WebViewId,
        request: XwidgetScriptRequestId,
        script: LispString,
    ) -> Result<(), String> {
        let script = String::from_utf8_lossy(script.as_bytes()).into_owned();
        let request = ScriptRequestId::new(request.get());
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::EvaluateScript(
                ScriptRequest {
                    request,
                    view: id,
                    source: script,
                    world: ScriptWorld::Page,
                },
            ))),
            "failed to queue WebView xwidget script",
        )
    }

    fn resize_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::SetModelSize {
                id,
                size: WebContentSize::new(width.max(1), height.max(1))
                    .expect("max(1) produces valid webview dimensions"),
            })),
            "failed to queue WebView xwidget resize",
        )
    }

    fn destroy_webkit_xwidget(&self, id: WebViewId) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Close { id })),
            "failed to queue WebView xwidget close",
        )
    }

    fn create_shader_surface(&self, request: ShaderSurfaceCreateRequest) -> Result<u32, String> {
        let source = match request.content {
            ShaderSurfaceContent::Shader {
                language,
                source,
                uniforms,
                channel0,
            } => {
                let uniforms: Vec<SurfaceUniformInit> = uniforms
                    .into_iter()
                    .map(|u| SurfaceUniformInit {
                        name: u.name,
                        value: u.value,
                        components: u.components,
                    })
                    .collect();
                // Validate synchronously on the Lisp thread so compile errors
                // become Lisp errors with naga diagnostics.
                let names: Vec<(String, u8)> = uniforms
                    .iter()
                    .map(|u| (u.name.clone(), u.components))
                    .collect();
                validate_surface_shader(language, &source, &names)?;
                SurfaceSource::Shader {
                    language: renderer_shader_language(language),
                    source,
                    uniforms,
                    channel0: renderer_channel_source(channel0),
                }
            }
            ShaderSurfaceContent::Pixels { data } => SurfaceSource::Pixels { data },
        };
        let surface_id = next_host_surface_id();
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::SurfaceCreate {
                id: surface_id,
                source,
                width: request.width,
                height: request.height,
                animate: request.animate,
                fps: request.fps,
                // Never evict imperative surfaces: Lisp holds the bare id
                // (`neomacs-surface-create`) and nothing would ever recreate
                // the texture — eviction would blank it permanently.
                recreatable: false,
            }),
            "failed to queue surface create",
        )?;
        Ok(surface_id)
    }

    fn set_shader_surface_uniform(
        &self,
        id: u32,
        name: &str,
        value: [f32; 4],
    ) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::SurfaceSetUniform {
                id,
                name: name.to_owned(),
                value,
            }),
            "failed to queue surface uniform update",
        )
    }

    fn destroy_shader_surface(&self, id: u32) -> Result<(), String> {
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::SurfaceFree { id }),
            "failed to queue surface destroy",
        )
    }

    #[cfg(feature = "neo-term")]
    fn create_terminal(&self, request: TerminalCreateRequest) -> Result<TerminalId, String> {
        let id = self.terminal_state.allocate()?;
        let reservation = self.terminal_state.shared.reserve(id)?;
        self.send_render_command(
            RenderCommand::Terminal(TerminalCommand::TerminalCreate {
                id,
                size: request.size,
                target: request.target,
                shell: request.shell,
            }),
            "failed to queue terminal create",
        )?;
        reservation.commit();
        Ok(id)
    }

    #[cfg(feature = "neo-term")]
    fn write_terminal(&self, id: TerminalId, data: Vec<u8>) -> Result<(), String> {
        self.terminal_state.require_active(id)?;
        self.send_render_command(
            RenderCommand::Terminal(TerminalCommand::TerminalWrite { id, data }),
            "failed to queue terminal input",
        )
    }

    #[cfg(feature = "neo-term")]
    fn resize_terminal(&self, id: TerminalId, size: TerminalGridSize) -> Result<(), String> {
        self.terminal_state.require_active(id)?;
        self.send_render_command(
            RenderCommand::Terminal(TerminalCommand::TerminalResize { id, size }),
            "failed to queue terminal resize",
        )
    }

    #[cfg(feature = "neo-term")]
    fn destroy_terminal(&self, id: TerminalId) -> Result<(), String> {
        let transition = self.terminal_state.shared.begin_destroy(id)?;
        self.send_render_command(
            RenderCommand::Terminal(TerminalCommand::TerminalDestroy { id }),
            "failed to queue terminal destroy",
        )?;
        transition.commit();
        Ok(())
    }

    #[cfg(feature = "neo-term")]
    fn set_floating_terminal(
        &self,
        id: TerminalId,
        placement: TerminalFloatPlacement,
    ) -> Result<(), String> {
        self.terminal_state.require_active(id)?;
        self.send_render_command(
            RenderCommand::Terminal(TerminalCommand::TerminalSetFloat { id, placement }),
            "failed to queue terminal placement",
        )
    }

    #[cfg(feature = "neo-term")]
    fn terminal_text(&self, id: TerminalId) -> Result<Option<String>, String> {
        self.terminal_state.visible_text(id)
    }

    fn set_frame_shader(
        &self,
        source: Option<(String, ShaderSurfaceLanguage, Vec<ShaderSurfaceUniformInit>)>,
    ) -> Result<(), String> {
        let validated = match source {
            // Validate + compose on the Lisp thread so compile errors signal
            // synchronously; the renderer receives the finished module with
            // the uniform accessors already composed in — `FramePost` only
            // records the name -> slot table and initial values.
            Some((source, language, uniforms)) => {
                let uniforms: Vec<SurfaceUniformInit> = uniforms
                    .into_iter()
                    .map(|u| SurfaceUniformInit {
                        name: u.name,
                        value: u.value,
                        components: u.components,
                    })
                    .collect();
                let names: Vec<(String, u8)> = uniforms
                    .iter()
                    .map(|u| (u.name.clone(), u.components))
                    .collect();
                Some((
                    validate_surface_shader(language, &source, &names)?,
                    renderer_shader_language(language),
                    uniforms,
                ))
            }
            None => None,
        };
        if validated.is_some()
            && self.render_capabilities.frame_shader_availability()
                == FrameShaderAvailability::SuppressedByQualityPolicy
        {
            return Err(
                "frame shaders are disabled by the active render-quality policy".to_owned(),
            );
        }
        let prepared = self
            .render_capabilities
            .prepare_frame_shader_request(validated.is_some());
        let request = prepared.id();
        let requested = validated.map(|(source, language, uniforms)| RequestedFrameShader {
            request,
            source,
            language,
            uniforms,
        });
        let composed = requested
            .as_ref()
            .map(RequestedFrameShader::as_render_command_payload);
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::FrameShaderSet { request, composed }),
            "failed to queue frame shader update",
        )?;
        prepared.commit();
        // Publish requested state only after the command has been accepted.
        // A full channel must not make Lisp believe an unqueued shader exists.
        match self.requested_frame_shader.lock() {
            Ok(mut current) => *current = requested,
            Err(poisoned) => *poisoned.into_inner() = requested,
        }
        Ok(())
    }

    fn set_frame_shader_uniform(&self, name: &str, value: [f32; 4]) -> Result<(), String> {
        let request = {
            let requested = match self.requested_frame_shader.lock() {
                Ok(requested) => requested,
                Err(poisoned) => poisoned.into_inner(),
            };
            requested
                .as_ref()
                .map(|requested| requested.request)
                .ok_or_else(|| "no frame shader installed".to_owned())?
        };
        match self.render_capabilities.frame_shader_execution(request) {
            FrameShaderExecution::Rejected | FrameShaderExecution::Absent => {
                return Err("no frame shader installed".to_owned());
            }
            FrameShaderExecution::SuppressedByQualityPolicy => {
                return Err(
                    "frame shaders are disabled by the active render-quality policy".to_owned(),
                );
            }
            FrameShaderExecution::Pending | FrameShaderExecution::Installed => {}
        }
        if self.render_capabilities.frame_shader_availability()
            == FrameShaderAvailability::SuppressedByQualityPolicy
        {
            return Err(
                "frame shaders are disabled by the active render-quality policy".to_owned(),
            );
        }
        self.send_render_command(
            RenderCommand::Asset(AssetCommand::FrameShaderSetUniform {
                request,
                name: name.to_owned(),
                value,
            }),
            "failed to queue frame shader uniform update",
        )?;
        // Keep the declarative request exact so device recovery replays the
        // latest live uniform values, not the original installation values.
        let mut requested = match self.requested_frame_shader.lock() {
            Ok(requested) => requested,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(requested) = requested.as_mut() {
            requested.update_uniform(name, value);
        }
        Ok(())
    }

    /// The render thread lost its wgpu device and rebuilt the GPU stack
    /// (`DisplayInputEvent::DisplayReset`). Every renderer-side media object
    /// is gone; re-resolve what this host owns.
    fn display_reset(&self) {
        tracing::warn!("display reset: re-resolving GPU-resident media after device loss");

        // Video sessions are restored by the authoritative native video
        // system with their original IDs. Keep evaluator memoization so the
        // retained presentation continues to reference those exact sessions;
        // clearing it here would create duplicate, orphaned decoders.
        match self.resolved_surfaces.lock() {
            Ok(mut memo) => *memo = ResolvedSurfaceMemo::default(),
            Err(poisoned) => *poisoned.into_inner() = ResolvedSurfaceMemo::default(),
        }

        // WebKit WPE views live outside the renderer (only their textures
        // died) and would survive; destroy the old views so re-creation on
        // the next walk does not leak living views.
        let old_webkits: Vec<WebViewId> = {
            let mut cache = match self.resolved_webkits.lock() {
                Ok(cache) => cache,
                Err(poisoned) => poisoned.into_inner(),
            };
            cache.drain().map(|(_, webkit)| webkit.webview_id).collect()
        };
        for id in old_webkits {
            if let Err(error) = self.send_render_command(
                RenderCommand::Asset(AssetCommand::WebView(WebViewCommand::Close { id })),
                "failed to queue stale WebKit destroy after display reset",
            ) {
                tracing::warn!(?id, %error, "display reset");
            }
        }

        // The frame shader is Lisp-visible state, not a cache: re-install
        // the exact composed module the renderer had.
        let requested_frame_shader = match self.requested_frame_shader.lock() {
            Ok(requested) => requested.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let composed = requested_frame_shader
            .as_ref()
            .map(RequestedFrameShader::as_render_command_payload);
        if composed.is_some()
            && self.render_capabilities.frame_shader_availability()
                != FrameShaderAvailability::SuppressedByQualityPolicy
            && let Err(error) = self.send_render_command(
                RenderCommand::Asset(AssetCommand::FrameShaderSet {
                    request: requested_frame_shader
                        .as_ref()
                        .expect("composed shader has a request")
                        .request,
                    composed,
                }),
                "failed to re-send frame shader after display reset",
            )
        {
            tracing::warn!(%error, "display reset");
        }

        // Re-upload every known image under its existing id: published
        // frames keep referencing those ids, so the renderer's kept CPU
        // frame re-textures as soon as the decodes land.
        self.image_catalog.invalidate_all();
    }

    fn debug_lose_device(&self) {
        if let Err(error) = self.send_render_command(
            RenderCommand::Asset(AssetCommand::DebugSimulateDeviceLoss),
            "failed to queue simulated device loss",
        ) {
            tracing::warn!(%error, "debug_lose_device");
        }
    }
}

fn frame_host_title(eval: &mut Context, frame_id: FrameId) -> LispString {
    let Some((selected_window_id, buffer_id, fallback_title, target_cols, fixed_title)) =
        eval.frame_manager().get(frame_id).map(|frame| {
            let fallback_title = frame.host_title_lisp_string();
            // GNU `x_set_name` (xfns.c:2309-2349): a `title' parameter
            // overrides the name for the native title, and an explicit
            // `name' stops `frame-title-format' from renaming the frame
            // (`x_implicitly_set_name' returns while `explicit_name').
            let fixed_title = frame.title.as_lisp_string().is_some() || frame.explicit_name;
            let buffer_id = match frame.selected_window() {
                Some(Window::Leaf { buffer_id, .. }) => Some(*buffer_id),
                _ => None,
            };
            let target_cols = if frame.char_width > 0.0 {
                ((frame.width as f32) / frame.char_width.max(1.0))
                    .floor()
                    .max(1.0) as usize
            } else {
                frame.width.max(1) as usize
            };
            (
                frame.selected_window,
                buffer_id,
                fallback_title,
                target_cols.max(1),
                fixed_title,
            )
        })
    else {
        return LispString::from_utf8("Neomacs");
    };
    if fixed_title {
        return fallback_title;
    }

    // GNU `x_consider_frame_title` selects the frame's selected window and
    // its buffer, then reads Vframe_title_format from the C global
    // (xdisp.c:14163-14171), so the buffer's binding and a live `let` decide.
    let format = match buffer_id {
        Some(buffer_id) => eval
            .variable_value_in_buffer(
                eval.buffer_manager().get(buffer_id),
                intern("frame-title-format"),
            )
            .unwrap_or(Value::NIL),
        None => eval
            .builtin_var_value_by_name("frame-title-format")
            .unwrap_or(Value::NIL),
    };
    if format.is_nil() {
        return fallback_title;
    }

    let rendered = neovm_core::emacs_core::xdisp::try_format_frame_title_for_display(
        eval,
        format,
        Value::make_window(selected_window_id.0),
        buffer_id.map(Value::make_buffer).unwrap_or(Value::NIL),
        target_cols,
    );
    match rendered {
        Ok(rendered) => rendered.as_lisp_string().cloned().unwrap_or(fallback_title),
        Err(flow) => {
            eval.defer_mode_line_display_flow(flow);
            fallback_title
        }
    }
}

#[cfg(test)]
fn adopt_existing_primary_gui_frame(eval: &mut Context) -> Result<(), String> {
    if eval
        .local_display_host_ref()
        .is_none_or(|host| !host.opening_gui_frame_pending())
    {
        return Ok(());
    }
    let Some((frame_id, width, height, visibility, decorated, background)) =
        eval.frame_manager().selected_frame().map(|frame| {
            (
                frame.id,
                frame.width,
                frame.height,
                frame.visibility,
                frame
                    .known_parameter(FrameParam::Undecorated)
                    .is_none_or(|value| value.is_nil()),
                neovm_core::emacs_core::InitialFrameBackground::from_frame(frame),
            )
        })
    else {
        return Ok(());
    };
    let fullscreen = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.known_parameter(FrameParam::Fullscreen))
        .and_then(|value| FrameFullscreen::from_symbol_value(&value));
    let title = frame_host_title(eval, frame_id);
    let grid = eval.resize_grid();
    let geometry_hints = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.gui_geometry_hints(grid))
        .ok_or_else(|| "selected GUI frame disappeared before adoption".to_string())?;
    let alpha = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.frame_alpha)
        .unwrap_or([-1.0; 2]);
    let limit = neovm_core::window::frame_alpha::lower_limit(
        eval.builtin_var_value_by_name("frame-alpha-lower-limit")
            .unwrap_or(Value::fixnum(20)),
    );
    let fullscreen_style = eval.ns_settings().fullscreen_style();
    eval.with_local_display_host(|_ctx, host| {
        host.set_gui_frame_alpha(frame_id, alpha, limit)?;
        host.realize_gui_frame(GuiFrameHostRequest {
            resize_request_id: None,
            frame_id,
            width,
            height,
            title,
            geometry_hints,
            visibility,
            decorated,
            fullscreen,
            fullscreen_style,
            override_redirect: false,
            background,
        })
    })
    .unwrap_or(Ok(()))
}

fn sync_gui_frame_title(eval: &mut Context, frame_id: FrameId) {
    let is_gui_frame = eval.frame_manager().get(frame_id).is_some_and(|frame| {
        frame.effective_window_system().is_some() && frame.parent_frame.as_frame_id().is_none()
    });
    if !is_gui_frame {
        return;
    }
    let title = frame_host_title(eval, frame_id);
    if eval.has_mode_line_display_flow() {
        return;
    }
    let file = title_bar_file(eval, frame_id);
    eval.with_local_display_host(|_ctx, host| {
        let _ = host.set_gui_frame_title(frame_id, title, file);
    });
}

/// The file whose icon goes with a title computed from `frame-title-format`.
/// GNU `ns_implicitly_set_name` (`src/nsfns.m:536`) takes it from the frame's
/// selected window, and leaves the icon alone when the frame has a `name' or
/// `title' of its own or `ns-use-proxy-icon' is nil.
fn title_bar_file(eval: &Context, frame_id: FrameId) -> TitleBarFile {
    // Only the NS surface binds the variable.
    let enabled = eval
        .builtin_var_value_by_name("ns-use-proxy-icon")
        .is_some_and(|value| value.is_truthy());
    let Some(frame) = eval
        .frame_manager()
        .get(frame_id)
        .filter(|frame| enabled && !frame.explicit_name)
        .filter(|frame| frame.title.as_lisp_string().is_none())
    else {
        return TitleBarFile::Unchanged;
    };
    let file = match frame.selected_window() {
        Some(Window::Leaf { buffer_id, .. }) => eval
            .buffer_manager()
            .get(*buffer_id)
            .and_then(|buffer| buffer.file_name_lisp_string().cloned()),
        _ => None,
    };
    TitleBarFile::Show(file)
}

#[cfg(test)]
fn sync_live_gui_frame_titles(eval: &mut Context) {
    let frame_ids = eval.frame_manager().frame_list();
    for frame_id in frame_ids {
        sync_gui_frame_title(eval, frame_id);
        if eval.has_mode_line_display_flow() {
            return;
        }
    }
}

/// GNU `prepare_menu_bars` (`src/xdisp.c:14265-14294`): evaluate
/// `frame-title-format` for eligible GUI frames before window layout.
fn sync_prepare_menu_bars_gui_frame_titles(eval: &mut Context) {
    let frame_ids = eval.frame_manager().frame_list();
    for frame_id in frame_ids {
        if !eval.prepare_menu_bars_wants_frame_title(frame_id) {
            continue;
        }
        sync_gui_frame_title(eval, frame_id);
        if eval.has_mode_line_display_flow() {
            return;
        }
    }
}

fn seed_gnu_default_gui_chrome_modes(eval: &mut Context) {
    eval.set_variable("menu-bar-mode", Value::T);
    eval.set_variable("tool-bar-mode", Value::T);
    eval.set_variable("compact-bar-mode", Value::NIL);
}

fn run_reused_gui_startup_frame_lisp(eval: &mut Context, frame_id: FrameId, body: &str) {
    let frame_value = Value::make_frame(frame_id.0);
    // Neo-only internal: read the live binding so a surrounding `let` is
    // saved and restored rather than silently ignored.
    let previous = eval.builtin_var_value_by_name("neomacs--reused-gui-startup-frame");
    eval.set_variable("neomacs--reused-gui-startup-frame", frame_value);
    let result = eval.eval_str(body);
    match previous {
        Some(value) => eval.set_variable("neomacs--reused-gui-startup-frame", value),
        None => {
            let _ = eval.eval_str("(makunbound 'neomacs--reused-gui-startup-frame)");
        }
    }
    result.expect("GNU GUI startup frame Lisp initialization should succeed");
}

fn initialize_reused_gui_startup_frame(eval: &mut Context, frame_id: FrameId) {
    seed_gnu_default_gui_chrome_modes(eval);
    // GNU gui_default_parameter seeds chrome at frame creation, before
    // early-init/frame-initialize applies user settings. Redisplay must never
    // replace those subsequent, authoritative frame-local requests.
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.set_known_parameter(FrameParam::MenuBarLines, Value::fixnum(1));
        frame.set_known_parameter(FrameParam::ToolBarLines, Value::fixnum(1));
    }

    // The graphical frame must own its initial matrix allocation before the
    // face-initialization Lisp can query it, as at GNU frame creation.
    neovm_core::emacs_core::window_cmds::adjust_frame_glyph_matrices(eval, frame_id);

    // Callers bootstrapping an existing GUI frame, including isolated test
    // fixtures, bypass faces.el:x-create-frame-with-faces. Apply its frame-local
    // Lisp initialization here. The GUI worker instead starts with a terminal
    // and lets Lisp create its opening graphical frame normally.
    run_reused_gui_startup_frame_lisp(
        eval,
        frame_id,
        r#"
        (when (frame-live-p neomacs--reused-gui-startup-frame)
          ;; GNU faces.el:x-create-frame-with-faces calls this before face
          ;; recalculation.  It installs x-alternatives-map on the frame's
          ;; terminal, including [M-backspace] -> M-DEL.
          (when (fboundp 'x-setup-function-keys)
            (x-setup-function-keys neomacs--reused-gui-startup-frame))
          ;; The reused startup frame bypasses GNU's normal
          ;; faces.el:x-create-frame-with-faces creation path.  Run the
          ;; frame-local face finalization from that path so frame parameters
          ;; such as foreground-color/background-color realize into the
          ;; default face cache before redisplay.
          (when (fboundp 'frame-set-background-mode)
            (frame-set-background-mode neomacs--reused-gui-startup-frame t))
          (when (fboundp 'face-set-after-frame-default)
            (face-set-after-frame-default
             neomacs--reused-gui-startup-frame
             (frame-parameters neomacs--reused-gui-startup-frame))))
        "#,
    );
    // The GNU face-finalization loop above mutates authoritative frame-local
    // Lisp specifications.  Bootstrap chrome is the first consumer of their
    // derived runtime form, so materialize once at this explicit read seam.
    eval.sync_runtime_faces_for_frame(frame_id);
    sync_selected_gui_chrome_state(eval);
}

/// GNU `tool-bar-mode` (tool-bar.el) runs `tool-bar-setup` once, when the
/// mode is enabled on a graphic display and the default `tool-bar-map` is
/// still the empty `(keymap)` it was created with. Neomacs creates the host
/// GUI frame before Lisp startup, so that one-time check is re-asked at the
/// chrome sync instead. It runs on every published frame, so it is three
/// direct reads rather than a parsed and evaluated probe form.
fn ensure_gnu_tool_bar_setup(eval: &mut Context) {
    // xdisp reads Vtool_bar_mode from the C global; tool-bar-map is a
    // per-buffer slot, read visibly like GNU's setup walk.
    let needs_setup = eval.obarray().fboundp("tool-bar-setup")
        && eval
            .builtin_var_value_by_name("tool-bar-mode")
            .is_some_and(|value| value.is_truthy())
        && eval
            .builtin_var_value_by_name("tool-bar-map")
            .is_some_and(|map| list_length(&map) == Some(1));
    if !needs_setup {
        return;
    }
    if let Err(err) = eval.eval_str("(tool-bar-setup)") {
        tracing::warn!("failed running GNU tool-bar setup: {err}");
    }
}

fn throw_on_input_active(eval: &Context) -> bool {
    // keyboard.c reads Vthrow_on_input from the C global (2805/3869); the
    // keyboard loop binds it dynamically, so the visible read is required.
    eval.builtin_var_value_by_name("throw-on-input")
        .is_some_and(|value| value.is_truthy())
}

fn sync_selected_gui_chrome_state(eval: &mut Context) {
    chrome_sync::sync_selected_gui_frame(eval);
    // GUI chrome collection evaluates dynamic menu/tool-bar forms and this
    // host callback cannot propagate their non-local control flow. Preserve
    // the last snapshot until GNU's `while-no-input` scope has finished.
    if throw_on_input_active(eval) {
        return;
    }

    let selected_gui_frame = eval
        .frame_manager()
        .selected_frame()
        .filter(|frame| frame.effective_window_system().is_some());
    let menu_enabled = selected_gui_frame.is_some_and(|frame| {
        frame
            .known_frame_parameter_int(FrameParam::MenuBarLines)
            .is_some_and(|lines| lines > 0)
    });
    let tool_enabled = selected_gui_frame.is_some_and(|frame| {
        frame
            .known_frame_parameter_int(FrameParam::ToolBarLines)
            .is_some_and(|lines| lines > 0)
    });
    if tool_enabled {
        ensure_gnu_tool_bar_setup(eval);
    }
    let selected_gui_frame_id = eval
        .frame_manager()
        .selected_frame()
        .filter(|frame| frame.effective_window_system().is_some())
        .map(|frame| frame.id);
    let menu_items = if menu_enabled {
        selected_gui_frame_id
            .map(|frame_id| {
                frame_layout::collect_with_bar_item_caches(eval, |eval, caches| {
                    caches.gui_menu_bar_items_for_frame(eval, frame_id)
                })
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // Layout's collection is `update_tool_bar`. Doing it here as well re-runs
    // item Lisp on a chrome-dirty window, because the collector skips its
    // cache until layout acknowledges that flag. Compact mode is the
    // exception: it has to know whether any item exists before choosing the
    // presentation. The separate tool bar does not.
    let compact_wanted = compact_bar_mode_enabled(eval);
    let tool_items = if tool_enabled && compact_wanted {
        selected_gui_frame_id
            .map(|frame_id| {
                frame_layout::collect_with_bar_item_caches(eval, |eval, caches| {
                    caches.gui_tool_bar_items_for_frame(eval, frame_id)
                })
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let compact_bar_enabled =
        compact_bar_mode_enabled(eval) && (!menu_items.is_empty() || !tool_items.is_empty());

    let mut geometry_hints = None;
    let grid = eval.resize_grid();
    if let Some(frame) = eval.frame_manager_mut().selected_frame_mut() {
        if frame.effective_window_system().is_none() {
            return;
        }
        let previous_geometry = (
            *frame.root_window().bounds(),
            frame.menu_bar_height,
            frame.tool_bar_height,
            frame.compact_bar_height,
        );
        // A shown GUI frame realizes its menu/tab/tool bars into the frame's
        // top margin (GNU's FRAME_TOP_MARGIN), so the window text area — and
        // the windows' tab/header lines — must sit below them.  The reused
        // initial GUI frame is created after `run()`'s interactive
        // `displays_chrome` pass, so it would otherwise keep the default
        // `false` and lay the root window at y=0, hidden behind the bars.
        // Mark it here (the GUI-only chrome sync) before the height-driven
        // `sync_window_area_bounds`, so the reflow reserves the chrome rows.
        frame.displays_chrome = true;
        frame.set_parameter(
            Value::symbol("compact-bar-lines"),
            Value::fixnum(if compact_bar_enabled { 1 } else { 0 }),
        );
        frame.sync_gui_bar_heights_from_parameters(if compact_bar_enabled {
            GuiBarPresentation::Compact
        } else {
            GuiBarPresentation::Separate
        });
        let geometry_changed = previous_geometry
            != (
                *frame.root_window().bounds(),
                frame.menu_bar_height,
                frame.tool_bar_height,
                frame.compact_bar_height,
            );
        let is_top_level = frame.parent_frame.as_frame_id().is_none();
        geometry_hints = Some((
            frame.id,
            is_top_level.then(|| frame.gui_geometry_hints(grid)),
            geometry_changed,
        ));
    }

    if let Some((frame_id, hints, geometry_changed)) = geometry_hints {
        if geometry_changed {
            // GNU bar-height changes adjust matrices after reflow. An unchanged
            // chrome sync must not consume a pending unused-font opening.
            neovm_core::emacs_core::window_cmds::adjust_frame_glyph_matrices(eval, frame_id);
        }
        if let Some(hints) = hints {
            eval.with_local_display_host(|_ctx, host| {
                let _ = host.set_gui_frame_geometry_hints(frame_id, hints);
            });
        }
    }

    chrome_sync::sync_native_menu_bar_if_applicable(
        eval,
        selected_gui_frame_id,
        menu_enabled,
        compact_bar_enabled,
    );
}

fn gui_frame_font_scale_from_observation(
    observation: neomacs_display_protocol::DisplayObservation,
) -> ResolvedFrameFontScale {
    let profile = resolve_frame_font_scale(observation, FrameFontScalePolicy::Automatic);
    tracing::info!(
        ?observation,
        source = ?profile.source(),
        logical_dpi = profile.font_sizing().layout_dpi(),
        "resolved GUI frame font scale"
    );
    profile
}

fn create_startup_evaluator_for_mode(mode: RuntimeMode, startup: &StartupOptions) -> Context {
    let evaluator = match mode {
        RuntimeMode::Raw => raw_source_bootstrap_evaluator(),
        RuntimeMode::BootstrapUse => {
            neovm_core::emacs_core::load_boot::load_runtime_image_with_features(
                RuntimeImageRole::Bootstrap,
                BOOTSTRAP_CORE_FEATURES,
                startup.dump_file_override.as_deref(),
            )
            .unwrap_or_else(|err| {
                panic!(
                    "bootstrap image should load: {}",
                    render_startup_image_error(&err)
                )
            })
        }
        RuntimeMode::FinalRun => {
            // Degrade by image availability instead of panicking on a
            // missing dump: a debug build after cargo clean (or before the
            // release-only cargo xtask fresh-build pipeline has run) has no
            // final image, which used to abort every debug launch. A dump
            // that exists but fails to load still panics loudly - that is
            // corruption, not absence. An explicit --dump-file keeps the
            // strict behavior.
            if startup.dump_file_override.is_some()
                || neovm_core::emacs_core::load::runtime_image_available(RuntimeImageRole::Final)
            {
                neovm_core::emacs_core::load_boot::load_runtime_image_with_features(
                    RuntimeImageRole::Final,
                    BOOTSTRAP_CORE_FEATURES,
                    startup.dump_file_override.as_deref(),
                )
                .unwrap_or_else(|err| {
                    panic!(
                        "final image should load: {}",
                        render_startup_image_error(&err)
                    )
                })
            } else if neovm_core::emacs_core::load::runtime_image_available(
                RuntimeImageRole::Bootstrap,
            ) {
                tracing::warn!(
                    "final runtime image not found; falling back to the bootstrap \
                     image (slower startup, compile-main lisp loads from source). \
                     Run cargo xtask fresh-build --release to build runtime images."
                );
                neovm_core::emacs_core::load_boot::load_runtime_image_with_features(
                    RuntimeImageRole::Bootstrap,
                    BOOTSTRAP_CORE_FEATURES,
                    None,
                )
                .unwrap_or_else(|err| {
                    panic!(
                        "bootstrap image should load: {}",
                        render_startup_image_error(&err)
                    )
                })
            } else {
                tracing::warn!(
                    "no runtime images found; bootstrapping from lisp sources \
                     (slow startup). Run cargo xtask fresh-build --release to \
                     build runtime images."
                );
                let mut evaluator = raw_source_bootstrap_evaluator();
                neovm_core::emacs_core::load::activate_runtime_evaluator(
                    &mut evaluator,
                    RuntimeImageRole::Final,
                )
                .unwrap_or_else(|err| {
                    panic!(
                        "source fallback should activate as a final runtime: {}",
                        render_startup_image_error(&err)
                    )
                });
                evaluator
            }
        }
    };
    // Image instantiation and bootstrap loading are the startup allocation
    // churn; release their dirty-page slack once, here, for every mode.
    jemalloc_release_startup_slack();
    evaluator
}

fn raw_source_bootstrap_evaluator() -> Context {
    // A source preload is image construction, not a user session.  The core
    // API's preload-only variant has no argv field, so user startup options
    // cannot reach loadup.el's final `(eval top-level t)`.  Context's
    // command-line-processed=t bootstrap default makes that tail inert; the
    // outer command loop starts the one real session after the final GUI/TTY
    // terminal has been installed.
    let invocation = source_bootstrap_loadup_invocation();
    neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_for_loadup(
        BOOTSTRAP_CORE_FEATURES,
        &invocation,
    )
    .expect("raw bootstrap should succeed")
}

fn source_bootstrap_loadup_invocation() -> LoadupInvocation {
    LoadupInvocation::PreloadOnly
}

fn raw_loadup_command_line(startup: &StartupOptions, dump_mode: LoadupDumpMode) -> Vec<OsString> {
    // A dump exits from loadup.el before its `(eval top-level t)` tail, so its
    // build argv is safe to expose in full.  Preload-only construction has no
    // command-line surface at all and therefore cannot call this function.
    let mut args = startup.forwarded_args.clone();
    if args.is_empty() {
        args.push(OsString::from(RuntimeMode::Raw.binary_name()));
    }

    // GNU emacs.c:2578 — `if (!no_loadup) ... loadup.el`. We achieve the
    // same effect at the argv level by skipping the `-l loadup` splice
    // when --no-loadup is set. The `--temacs=...` mode below still
    // appends so that the rest of dump bookkeeping continues to run.
    let has_internal_loadup_marker = args
        .get(1)
        .is_some_and(|arg| arg == "-l" || arg == "--load")
        && args.get(2).is_some_and(|arg| arg == "loadup");
    if !startup.no_loadup && !has_internal_loadup_marker {
        args.splice(1..1, ["-l", "loadup"].map(OsString::from));
    }

    let has_temacs_mode = args
        .iter()
        .any(|arg| arg == "-temacs" || args::split_inline_value(arg).0 == "--temacs");
    if !has_temacs_mode {
        args.push(OsString::from(format!(
            "--temacs={}",
            dump_mode.as_gnu_string()
        )));
    }

    args
}

fn raw_dump_loadup_invocation(
    startup: &StartupOptions,
    dump_mode: LoadupDumpMode,
) -> LoadupInvocation {
    LoadupInvocation::Dump(
        LoadupDumpInvocation::new(dump_mode, raw_loadup_command_line(startup, dump_mode))
            .with_build_details(BuildDetails::from_omit_flag(startup.no_build_details)),
    )
}

/// GNU `main`'s last steps before its first `Frecursive_edit`
/// (src/emacs.c:2618-2636): run `after-pdump-load-hook`, then
/// `set_initial_minibuffer_mode`, which puts ` *Minibuf-0*` in
/// `minibuffer-inactive-mode`.  Every startup path calls this right before
/// `recursive_edit`.
fn prepare_first_recursive_edit(evaluator: &mut Context) {
    neovm_core::emacs_core::load::maybe_run_after_pdump_load_hook(evaluator);
    if let Err(flow) = neovm_core::emacs_core::minibuffer::set_initial_minibuffer_mode(evaluator) {
        tracing::warn!("set_initial_minibuffer_mode signalled: {flow:?}");
    }
}

fn load_neomacs_gui_term_layer(evaluator: &mut Context) {
    if evaluator
        .eval_str("(featurep 'neo-win)")
        .is_ok_and(|value| !value.is_nil())
    {
        return;
    }

    evaluator
        .eval_str("(provide 'neomacs)")
        .expect("GUI terminal layer should advertise the Neomacs backend");

    let load_path = get_load_path(
        evaluator.variables(),
        evaluator.edit.buffers.current_buffer(),
    );
    for library in ["term/common-win", "term/neo-win"] {
        let Some(path) = find_file_in_load_path(library, &load_path) else {
            panic!("required GUI terminal library should be found: {library}");
        };
        tracing::info!("Loading Neomacs GUI terminal layer: {library}");
        load_file(evaluator, &path).unwrap_or_else(|err| {
            panic!("failed to load {library}: {err:?}");
        });
    }
}

/// Run native dispatch on its owning thread, join the evaluator on shutdown,
/// and preserve daemon re-exec semantics when Lisp requests a restart.
/// The channels and shared state a GUI connection needs, built from an event
/// loop. A connection opened at startup and one opened later differ only in the
/// loop they are built from and the thread that runs the render loop, so both
/// callers build this the same way.
struct GuiRuntime {
    render_waker: GuiEventLoopWaker,
    emacs_comms: EmacsComms,
    render_comms: RenderComms,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
    startup_ready: neomacs_display_runtime::render_thread::InitialWindowReceiver,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
}

/// `None` when the renderer cannot accept the initial font preferences, which
/// is the condition the startup path treats as a failed launch.
fn build_gui_runtime(
    event_loop: &RenderEventLoop,
    bootstrap_display: &BootstrapDisplayConfig,
    font_observer: &neomacs_display_runtime::font_defaults::FontDefaultsObserver,
) -> Option<GuiRuntime> {
    let render_waker = GuiEventLoopWaker::new(event_loop.create_proxy());
    let image_decoder = neomacs_display_runtime::render_thread::ImageDecoder::new();
    let image_decode_client = image_decoder.client();

    let comms = ThreadComms::new().with_image_decoder(image_decoder);
    let (emacs_comms, render_comms) = comms.split();
    if let BootstrapDisplayKind::Gui { identity, .. } = &bootstrap_display.kind
        && let Some(options) =
            platform_startup::initial_wayland_font_render_options(identity.backend(), font_observer)
    {
        // Queue the startup snapshot before the native loop can paint. Font
        // openings already see this same connection-owned preference value.
        if let Err(error) =
            emacs_comms
                .cmd_tx
                .send(RenderCommand::Config(ConfigCommand::SetFontRenderOptions(
                    options,
                )))
        {
            tracing::error!(%error, "failed to queue initial font rendering preferences");
            return None;
        }
    }
    let (startup_reply, startup_ready) =
        neomacs_display_runtime::render_thread::InitialWindowReply::channel(
            event_loop.create_proxy(),
        );
    Some(GuiRuntime {
        render_waker,
        emacs_comms,
        render_comms,
        startup_reply,
        startup_ready,
        image_decode_client,
        gui_image_metadata: Arc::new(
            neomacs_display_runtime::render_thread::ImageRenderState::default(),
        ),
        shared_monitors: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
        shared_terminals: RenderLoopTerminals::new(),
    })
}

fn run_gui_main_thread(
    event_loop: RenderEventLoop,
    mode: RuntimeMode,
    startup: StartupOptions,
    daemon_notifier: Option<neovm_core::emacs_core::eval::DaemonNotifier>,
    bootstrap_display: BootstrapDisplayConfig,
    font_observer: neomacs_display_runtime::font_defaults::FontDefaultsObserver,
    startup_execution_speed: Option<
        neomacs_display_runtime::startup_execution_speed::StartupExecutionSpeed,
    >,
    restart_plan: process_restart::ProcessRestartPlan,
) {
    let gui_restart_session = if startup.daemon.is_some() {
        process_restart::RestartSessionKind::Daemon
    } else {
        process_restart::RestartSessionKind::Gui
    };
    let restart_preflight = restart_plan.preflight();
    let discover_font_catalog_ahead = should_discover_font_catalog_ahead(mode, &startup);
    let Some(gui) = build_gui_runtime(&event_loop, &bootstrap_display, &font_observer) else {
        return;
    };
    let GuiRuntime {
        render_waker,
        emacs_comms,
        render_comms,
        startup_reply,
        startup_ready,
        image_decode_client,
        gui_image_metadata,
        shared_monitors,
        shared_terminals,
    } = gui;

    let evaluator_handle = spawn_gui_evaluator_worker(
        mode,
        startup,
        daemon_notifier,
        restart_preflight,
        startup_reply,
        bootstrap_display,
        font_observer,
        emacs_comms,
        image_decode_client,
        Arc::clone(&gui_image_metadata),
        Arc::clone(&shared_monitors),
        shared_terminals.clone(),
        render_waker.clone(),
    );
    if discover_font_catalog_ahead
        && let Err(error) = neomacs_font_materializer::discover_system_font_catalog_ahead()
    {
        tracing::warn!(
            %error,
            "font catalog discovery thread unavailable; the first font owner discovers it"
        );
    }

    // Enter winit immediately. Its startup lifecycle waits without blocking
    // native dispatch, and creates the first window only with font-owned size.
    tracing::info!("GUI event loop entering on OS main thread while evaluator prepares");
    let render_result = run_render_loop_current_thread(
        event_loop,
        render_comms,
        startup_ready,
        "Neomacs".to_string(),
        Arc::clone(&gui_image_metadata),
        Arc::clone(&shared_monitors),
        shared_terminals,
        startup_execution_speed,
    );
    if let Err(err) = &render_result {
        match err {
            RenderLoopError::StartupInterrupted(interrupt) => {
                // One line. The render loop does not also log this failure.
                eprintln!("neomacs: {err}");
                // Native display loss can happen while the evaluator is inside an
                // external font/image read. Joining it would reintroduce the startup
                // hang. Main-thread native cleanup has completed; remaining preparation
                // workers must not delay termination of the failed process.
                match interrupt {
                    // One status for every GpuStartupKind. The line printed
                    // above names the kind. These failures all mean the GUI
                    // did not start, so they share the cancelled-startup exit.
                    StartupInterrupt::Gpu(_) | StartupInterrupt::Closed { .. } => {
                        exit_cancelled_gui_startup(1)
                    }
                }
            }
            RenderLoopError::Preparation { .. } | RenderLoopError::EventLoop(_) => {
                tracing::error!("GUI event loop exited with error: {err}");
                eprintln!("neomacs: {err}");
            }
        }
    }
    let exit_disposition = render_loop_exit_disposition(&render_result);

    let evaluator_exit = match evaluator_handle.join() {
        Ok(exit) => exit,
        Err(payload) => {
            if exit_disposition == ProcessExitDisposition::BypassForeignFinalizers {
                // The panic hook already reported the failure. Unwinding the
                // process would enter the same blocked foreign finalizers.
                exit_cancelled_gui_startup(101);
            }
            std::panic::resume_unwind(payload);
        }
    };

    if evaluator_exit.restart {
        restart_plan.execute_or_log_failure(gui_restart_session, exit_disposition);
    }
    let exit_code = if evaluator_exit.exit_code != 0 {
        evaluator_exit.exit_code
    } else if render_result.is_err() {
        1
    } else {
        0
    };
    finish_process_exit(exit_code, exit_disposition);
}

/// Give the evaluator its own stack while the OS main thread hosts Winit;
/// publish startup failure to the native owner if evaluator preparation panics.
fn spawn_gui_evaluator_worker(
    mode: RuntimeMode,
    startup: StartupOptions,
    daemon_notifier: Option<neovm_core::emacs_core::eval::DaemonNotifier>,
    restart_preflight: neovm_core::emacs_core::eval::ProcessRestartPreflight,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
    bootstrap_display: BootstrapDisplayConfig,
    font_observer: neomacs_display_runtime::font_defaults::FontDefaultsObserver,
    emacs_comms: EmacsComms,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
    render_waker: GuiEventLoopWaker,
) -> std::thread::JoinHandle<EvaluatorExit> {
    let cmd_tx_for_panic = emacs_comms.cmd_tx.clone();
    let render_waker_for_panic = render_waker.clone();
    std::thread::Builder::new()
        .name("neomacs-evaluator".to_string())
        // GNU grows the main C stack before Lisp startup.  In the GUI
        // topology the Lisp evaluator is the Emacs main thread semantically,
        // but it runs on a Rust worker so winit can own the OS main thread.
        // Give that worker an explicit native stack instead of relying on
        // pthread defaults chosen before increase_stack_limit runs.
        .stack_size(GUI_EVALUATOR_THREAD_STACK_SIZE)
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_gui_evaluator_worker(
                    mode,
                    startup,
                    daemon_notifier,
                    restart_preflight,
                    startup_reply,
                    bootstrap_display,
                    font_observer,
                    emacs_comms,
                    image_decode_client,
                    gui_image_metadata,
                    shared_monitors,
                    shared_terminals,
                    render_waker,
                )
            }));
            match outcome {
                Ok(exit) => exit,
                Err(payload) => {
                    let _ = cmd_tx_for_panic
                        .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown));
                    render_waker_for_panic.wake();
                    std::panic::resume_unwind(payload);
                }
            }
        })
        .expect("Failed to spawn GUI evaluator worker")
}

/// The half of a late GUI connection that stays on the thread owning the winit
/// event loop. The loop is not `Send`, so that thread keeps it for the life of
/// the connection and runs the loop itself.
struct LateGuiRenderSide {
    event_loop: neomacs_display_runtime::render_thread::RenderEventLoop,
    render_comms: RenderComms,
    startup_ready: neomacs_display_runtime::render_thread::InitialWindowReceiver,
    gui_image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
}

/// The half that crosses to the Lisp thread, which installs the host.
struct LateGuiHandoff {
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    display: BootstrapDisplayConfig,
    font_observer: neomacs_display_runtime::font_defaults::FontDefaultsObserver,
    render_waker: GuiEventLoopWaker,
    emacs_comms: EmacsComms,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
}

/// Result of waiting for a [`BoundedWorkerHandle`] to complete and join within
/// a deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundedJoinOutcome {
    Joined,
    TimedOut,
}

/// Worker thread handle whose completion signal fires strictly *after* the
/// worker closure and every resource it captures have finished dropping (on
/// both normal return and panic unwind), and whose bounded join never blocks
/// past its deadline even if teardown or thread exit stalls.
///
pub(crate) struct BoundedWorkerHandle {
    done_rx: crossbeam_channel::Receiver<()>,
    thread: WorkerThread,
}

/// The thread a [`BoundedWorkerHandle`]'s body runs on.
enum WorkerThread {
    Owned(std::thread::JoinHandle<()>),
    /// Someone else's thread, which runs the body when it gets to it. There is
    /// nothing to join. Whoever sets the flag first decides whether the body
    /// runs.
    #[cfg(target_os = "macos")]
    Borrowed {
        claimed: Arc<std::sync::atomic::AtomicBool>,
    },
}

/// Wrap `body` so the returned receiver fires after `body` and everything it
/// captures have been dropped.
fn signal_completion<F>(body: F) -> (crossbeam_channel::Receiver<()>, impl FnOnce() + Send)
where
    F: FnOnce() + Send + 'static,
{
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
    let run = move || {
        struct CompletionSignal(Option<crossbeam_channel::Sender<()>>);
        impl Drop for CompletionSignal {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        // `_signal` lives in this outer frame while `body` is moved
        // by value into `run_body`, so every resource captured by
        // `body` finishes dropping (on both normal exit and panic
        // unwind) before `_signal` drops and wakes the waiter.
        let _signal = CompletionSignal(Some(done_tx));
        fn run_body<F: FnOnce()>(body: F) {
            body();
        }
        run_body(body);
    };
    (done_rx, run)
}

impl BoundedWorkerHandle {
    pub(crate) fn spawn<F>(name: &str, body: F) -> std::io::Result<Self>
    where
        F: FnOnce() + Send + 'static,
    {
        let (done_rx, run) = signal_completion(body);
        let join_handle = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(run)?;
        Ok(Self {
            done_rx,
            thread: WorkerThread::Owned(join_handle),
        })
    }

    /// Prepare `body` to run on a thread this handle does not own.
    #[cfg(target_os = "macos")]
    pub(crate) fn for_borrowed_thread<F>(body: F) -> (Self, Box<dyn FnOnce() + Send>)
    where
        F: FnOnce() + Send + 'static,
    {
        let claimed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let claim = Arc::clone(&claimed);
        let (done_rx, run) = signal_completion(move || {
            if !claim.swap(true, std::sync::atomic::Ordering::AcqRel) {
                body();
            }
        });
        let handle = Self {
            done_rx,
            thread: WorkerThread::Borrowed { claimed },
        };
        (handle, Box::new(run))
    }

    /// Prevent a body that has not started from ever running. Returns whether
    /// that succeeded.
    fn cancel_unstarted(&self) -> bool {
        match &self.thread {
            WorkerThread::Owned(_) => false,
            #[cfg(target_os = "macos")]
            WorkerThread::Borrowed { claimed } => {
                !claimed.swap(true, std::sync::atomic::Ordering::AcqRel)
            }
        }
    }

    pub(crate) fn join_bounded(self, timeout: Duration) -> BoundedJoinOutcome {
        let deadline = Instant::now() + timeout;
        if let Err(crossbeam_channel::RecvTimeoutError::Timeout) =
            self.done_rx.recv_deadline(deadline)
        {
            return BoundedJoinOutcome::TimedOut;
        }
        let join_handle = match self.thread {
            WorkerThread::Owned(join_handle) => join_handle,
            #[cfg(target_os = "macos")]
            WorkerThread::Borrowed { .. } => return BoundedJoinOutcome::Joined,
        };
        // `done_rx` only fires after `body` and all its captures have finished
        // dropping, even on panic unwind. Wait within the same deadline for
        // OS/TLS thread exit so `join()` itself cannot block.
        while !join_handle.is_finished() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return BoundedJoinOutcome::TimedOut;
            };
            std::thread::sleep(remaining.min(Duration::from_millis(2)));
        }
        let _ = join_handle.join();
        BoundedJoinOutcome::Joined
    }
}

/// Whether normal process exit (`return` / `std::process::exit`) is safe, or a
/// detached GPU/driver startup worker may still be inside foreign loader code
/// (`dlopen` / Vulkan / LLVM static initializers) so libc's `_dl_fini` must be
/// bypassed via `_exit` / `TerminateProcess` (#1453).
#[must_use = "process exit must honor the finalizer-bypass disposition"]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessExitDisposition {
    Normal,
    BypassForeignFinalizers,
}

fn render_loop_exit_disposition(
    result: &Result<neomacs_display_runtime::render_thread::RenderLoopExit, RenderLoopError>,
) -> ProcessExitDisposition {
    let bypass = match result {
        Ok(exit) => exit.requires_finalizer_bypass(),
        Err(err) => err.requires_finalizer_bypass(),
    };
    if bypass {
        ProcessExitDisposition::BypassForeignFinalizers
    } else {
        ProcessExitDisposition::Normal
    }
}

fn finish_process_exit(exit_code: i32, disposition: ProcessExitDisposition) {
    match disposition {
        ProcessExitDisposition::BypassForeignFinalizers => {
            exit_cancelled_gui_startup(exit_code);
        }
        ProcessExitDisposition::Normal => {
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
    }
}

/// Owned shutdown handle for a late graphical connection opened by an unhosted
/// daemon. Held on `run()`'s stack so daemon shutdown cleanly stops and joins
/// the off-main-thread render loop instead of leaving it detached, and
/// propagates any cancelled GPU startup worker to process exit (#1453).
#[derive(Clone, Default)]
struct LateGuiConnectionHandle {
    inner: Arc<Mutex<Option<ActiveLateGuiConnection>>>,
    bypass_foreign_finalizers: Arc<std::sync::atomic::AtomicBool>,
    /// Sends module finalizers through this connection's render loop, which
    /// keeps serving them while a native menu holds the main thread.
    #[cfg(target_os = "macos")]
    finalizer_guard: Arc<Mutex<Option<neovm_core::MainThreadFinalizerGuard>>>,
}

struct ActiveLateGuiConnection {
    cmd_tx: neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: GuiEventLoopWaker,
    render_state: SharedImageRenderState,
    render_thread: BoundedWorkerHandle,
}

impl ActiveLateGuiConnection {
    fn stop_and_join_bounded(self, timeout: Duration) -> BoundedJoinOutcome {
        // Out-of-band atomic shutdown cannot be dropped by a full command queue.
        self.render_state.request_shutdown();
        let _ = self
            .cmd_tx
            .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown));
        self.render_waker.wake();
        let outcome = self.render_thread.join_bounded(timeout);
        if outcome == BoundedJoinOutcome::TimedOut {
            tracing::warn!(
                ?timeout,
                "late graphical render thread did not finish teardown within bound; continuing shutdown"
            );
        }
        outcome
    }
}

impl LateGuiConnectionHandle {
    fn install(&self, active: ActiveLateGuiConnection) {
        let mut slot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(active);
    }

    #[cfg(target_os = "macos")]
    fn route_finalizers(&self, render_loop: RenderLoopMainThreadExecutor) {
        let guard = neovm_core::install_main_thread_finalizer_dispatcher(Arc::new(
            GuiMainThreadFinalizerDispatcher {
                executor: Arc::new(LateRenderLoopExecutor { render_loop }),
            },
        ));
        *self
            .finalizer_guard
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(guard);
    }

    fn latch_finalizer_bypass(&self) {
        self.bypass_foreign_finalizers
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn record_render_loop_result(
        &self,
        result: &Result<neomacs_display_runtime::render_thread::RenderLoopExit, RenderLoopError>,
    ) {
        if render_loop_exit_disposition(result) == ProcessExitDisposition::BypassForeignFinalizers {
            self.latch_finalizer_bypass();
        }
    }

    fn shutdown_and_join(&self) -> ProcessExitDisposition {
        self.shutdown_and_join_with_timeout(Duration::from_secs(2))
    }

    fn shutdown_and_join_with_timeout(&self, timeout: Duration) -> ProcessExitDisposition {
        #[cfg(target_os = "macos")]
        drop(
            self.finalizer_guard
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
        let active = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(active) = active
            && active.stop_and_join_bounded(timeout) == BoundedJoinOutcome::TimedOut
        {
            self.latch_finalizer_bypass();
        }
        if self
            .bypass_foreign_finalizers
            .load(std::sync::atomic::Ordering::Acquire)
        {
            ProcessExitDisposition::BypassForeignFinalizers
        } else {
            ProcessExitDisposition::Normal
        }
    }
}

/// Open a connection and split it into the half that runs the loop and the half
/// that installs the host. Must run on the thread that will run the loop.
fn open_late_gui_connection(
    system_name: &str,
    interactivity: Interactivity,
    explicit_display: Option<&neomacs_display_runtime::display_identity::ExplicitDisplayRequest>,
) -> Result<(LateGuiHandoff, LateGuiRenderSide), String> {
    // The loop cannot leave this thread, so the builder has to allow an
    // off-main-thread one; the Lisp thread asking for the frame is inside
    // Emacs's outer command loop and cannot host it.
    let host = neomacs_display_runtime::render_thread::open_gui_connection_host_any_thread(
        system_name,
        explicit_display,
    )?;
    let setup = finish_gui_connection(interactivity, &host)?;
    let BootstrapDisplayKind::Gui { identity, .. } = &setup.display.kind else {
        return Err("late graphical connection requires a graphical display".to_owned());
    };
    let identity = identity.clone();
    let event_loop = neomacs_display_runtime::render_thread::take_gui_event_loop(host);
    let runtime = build_gui_runtime(&event_loop, &setup.display, &setup.font_observer)
        .ok_or_else(|| "the renderer refused the initial font preferences".to_owned())?;
    let GuiRuntime {
        render_waker,
        emacs_comms,
        render_comms,
        startup_reply,
        startup_ready,
        image_decode_client,
        gui_image_metadata,
        shared_monitors,
        shared_terminals,
    } = runtime;
    Ok((
        LateGuiHandoff {
            identity,
            display: setup.display,
            font_observer: setup.font_observer,
            render_waker,
            emacs_comms,
            image_decode_client,
            gui_image_metadata: Arc::clone(&gui_image_metadata),
            shared_monitors: Arc::clone(&shared_monitors),
            shared_terminals: shared_terminals.clone(),
            startup_reply,
        },
        LateGuiRenderSide {
            event_loop,
            render_comms,
            startup_ready,
            gui_image_metadata,
            shared_monitors,
            shared_terminals,
        },
    ))
}

/// Opens a graphical connection for a daemon that started without one.
///
/// The compositor this frontend targets is hosted in the same process and boots
/// after Emacs, so no connection exists at startup and the daemon runs unhosted
/// at `HostRouteTier::NoHost`. When the first graphical frame is asked for, the
/// connection is opened and the render loop started on the thread
/// [`RenderLoopHost`] names.
///
/// That thread exists because the winit event loop is not `Send`: it can only
/// be created and run on one thread, and the Lisp thread that asks for the
/// frame is inside Emacs's outer command loop. So the loop stays there and only
/// the pieces the Lisp thread needs cross back.
struct LateGraphicalConnectionEstablisher {
    startup: StartupOptions,
    interactivity: Interactivity,
    /// The publisher the daemon installed for its deferred auxiliary
    /// terminals. The connection reuses it rather than installing another,
    /// which would replace the connection the outer command loop reads.
    input: neovm_core::host_input::HostInputPublisher,
    /// The daemon's registry of `neomacsclient -t` terminals. The GUI redisplay
    /// a connection installs replaces the daemon's boot redisplay, so it has to
    /// keep rendering these terminals itself.
    secondary_ttys: secondary_tty::SecondaryTtyRegistry,
    /// Owned handle populated once the late render loop is installed so daemon
    /// shutdown stops and joins the render thread cleanly.
    connection_handle: LateGuiConnectionHandle,
    render_loop_host: RenderLoopHost,
}

impl GraphicalConnectionEstablisher for LateGraphicalConnectionEstablisher {
    /// Validate `display` against the reachable process-environment displays
    /// *before* building winit's one-shot event loop so mismatched or missing
    /// display names never spend the event loop or disagree with post-install
    /// admission.
    fn open(&mut self, display: Option<&str>) -> Result<Option<OpenedGraphicalConnection>, String> {
        let explicit_display =
            match neomacs_display_runtime::display_identity::plan_late_daemon_display_from_env(
                display,
            ) {
                neomacs_display_runtime::display_identity::LateDaemonDisplayPlan::Ready(
                    explicit,
                ) => explicit,
                neomacs_display_runtime::display_identity::LateDaemonDisplayPlan::NoDisplayAvailable => {
                    return Ok(None);
                }
                neomacs_display_runtime::display_identity::LateDaemonDisplayPlan::MismatchedDisplay(
                    reason,
                ) => return Err(reason),
            };
        tracing::info!("opening a late graphical connection");
        let system_name = graphical_system_name();
        let interactivity = self.interactivity;
        // The installation parks the native settings owner here; the
        // connection thread's handle drops it when that thread exits.
        let font_observer_owner: Arc<
            Mutex<Option<neomacs_display_runtime::font_defaults::FontDefaultsObserver>>,
        > = Arc::default();
        let render_font_observer_owner = Arc::clone(&font_observer_owner);
        let connection_handle_for_thread = self.connection_handle.clone();
        let (handoff_tx, handoff_rx) = crossbeam_channel::bounded(1);
        let run_connection = move || {
            let (handoff, render_side) = match open_late_gui_connection(
                &system_name,
                interactivity,
                explicit_display.as_ref(),
            ) {
                Ok(parts) => parts,
                Err(error) => {
                    let _ = handoff_tx.send(Err(error));
                    return;
                }
            };
            if handoff_tx.send(Ok(handoff)).is_err() {
                // The Lisp thread went away before the connection was ready.
                return;
            }
            let LateGuiRenderSide {
                event_loop,
                render_comms,
                startup_ready,
                gui_image_metadata,
                shared_monitors,
                shared_terminals,
            } = render_side;
            struct MarkRendererExitedOnDrop(SharedImageRenderState);
            impl Drop for MarkRendererExitedOnDrop {
                fn drop(&mut self) {
                    self.0.mark_renderer_exited();
                }
            }
            let _mark_exited = MarkRendererExitedOnDrop(Arc::clone(&gui_image_metadata));
            let result = run_render_loop_current_thread(
                event_loop,
                render_comms,
                startup_ready,
                "Neomacs".to_owned(),
                gui_image_metadata,
                shared_monitors,
                shared_terminals,
                // A daemon opens its display after its startup has run.
                None,
            );
            connection_handle_for_thread.record_render_loop_result(&result);
            drop(_mark_exited);
            drop(render_font_observer_owner);
            if let Err(error) = result {
                tracing::error!(%error, "late graphical render loop exited with error");
            }
        };
        let render_thread = self
            .render_loop_host
            .start(run_connection)
            .map_err(|error| format!("failed to start the GUI connection thread: {error}"))?;

        // A daemon whose compositor has not come up must keep the ordinary
        // refusal rather than report a launch failure, which is what the
        // startup path does when a daemon finds no display either. Bound the
        // wait so a compositor that stalls mid-constructor cannot hang the
        // evaluator indefinitely.
        const LATE_HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
        let handoff = match handoff_rx.recv_timeout(LATE_HANDOFF_TIMEOUT) {
            Ok(Ok(handoff)) => handoff,
            Ok(Err(error)) => {
                let _ = render_thread.join_bounded(Duration::from_secs(2));
                tracing::warn!(%error, "daemon continuing without graphical hosting");
                return Ok(None);
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                let _ = render_thread.join_bounded(Duration::from_secs(2));
                tracing::warn!("the GUI connection thread exited before reporting");
                return Ok(None);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
                if render_thread.cancel_unstarted() =>
            {
                // The main thread was busy, for example in a module that asked
                // for this frame. Nothing was opened, so a later request can
                // still succeed.
                tracing::warn!(
                    timeout = ?LATE_HANDOFF_TIMEOUT,
                    "the main thread was too busy to open the graphical connection"
                );
                return Ok(None);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                // Dropping `handoff_rx` causes any late send from the stalled
                // constructor to fail without installing; winit's one-shot
                // event loop stays consumed so recovery requires restarting
                // the daemon. The constructor thread stays detached, so bypass
                // foreign finalizers on exit.
                self.connection_handle.latch_finalizer_bypass();
                drop(handoff_rx);
                tracing::warn!(
                    timeout = ?LATE_HANDOFF_TIMEOUT,
                    "timed out waiting for late graphical connection constructor; daemon continuing without graphical hosting (restart daemon to recover)"
                );
                return Ok(None);
            }
        };
        let LateGuiHandoff {
            identity,
            display,
            font_observer,
            render_waker,
            emacs_comms,
            image_decode_client,
            gui_image_metadata,
            shared_monitors,
            shared_terminals,
            startup_reply,
        } = handoff;
        let startup = self.startup.clone();
        let host_input = self.input.clone();
        let secondary_ttys = self.secondary_ttys.clone();
        let connection_handle = self.connection_handle.clone();
        Ok(Some(OpenedGraphicalConnection {
            identity,
            install: Box::new(move |eval: &mut Context| {
                // Build host & spawn the input bridge BEFORE committing the
                // display host onto `eval` so a thread-spawn failure never
                // leaves a half-installed GUI host behind.
                let (host, input_publisher, input, font_display) = prepare_gui_host(
                    eval,
                    &startup,
                    &display,
                    startup_reply,
                    &emacs_comms,
                    &render_waker,
                    image_decode_client,
                    &gui_image_metadata,
                    shared_terminals,
                    GuiHostInstall::Late { input: host_input },
                );
                let mut font_observer = font_observer;
                if let Err(error) = spawn_gui_input_bridge(
                    emacs_comms.input_rx,
                    input_publisher,
                    &mut font_observer,
                    emacs_comms.cmd_tx.clone(),
                    render_waker.clone(),
                    font_display,
                ) {
                    // Disconnect first-window handshake and stop the render
                    // thread cleanly (with QSBR reclamation suspended) before
                    // reporting failure.
                    drop(host);
                    let active = ActiveLateGuiConnection {
                        cmd_tx: emacs_comms.cmd_tx,
                        render_waker,
                        render_state: gui_image_metadata,
                        render_thread,
                    };
                    let rollback_outcome = eval.with_reclaim_suspended_for_os_wait(
                        "main::late_gui_rollback_shutdown",
                        |_| active.stop_and_join_bounded(Duration::from_secs(2)),
                    );
                    if rollback_outcome == BoundedJoinOutcome::TimedOut {
                        connection_handle.latch_finalizer_bypass();
                    }
                    return Err(error);
                }
                // The daemon's own terminals hold the same publisher, so this
                // handle is free to drop.
                drop(input);
                eval.set_display_host(host);
                eval.set_native_menu_bar_refresh_handler(
                    neovm_core::emacs_core::menu::native_menu_bar::build_deep_snapshot,
                );
                install_gui_redisplay(
                    eval,
                    &display,
                    emacs_comms.frame_tx,
                    &emacs_comms.cmd_tx,
                    Some(&render_waker),
                    secondary_ttys,
                );
                install_gui_idle_maintenance(
                    eval,
                    &emacs_comms.cmd_tx,
                    &emacs_comms.auxiliary_scroll_coverage,
                    Some(&render_waker),
                );
                let initial_monitors = eval
                    .with_reclaim_suspended_for_os_wait("main::late_gui_initial_monitors", |_| {
                        wait_initial_monitor_snapshot(&shared_monitors)
                    });
                neovm_core::emacs_core::builtins::set_neomacs_monitor_info(initial_monitors);
                *font_observer_owner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(font_observer);
                #[cfg(target_os = "macos")]
                connection_handle.route_finalizers(RenderLoopMainThreadExecutor {
                    cmd_tx: emacs_comms.cmd_tx.clone(),
                    render_waker: render_waker.clone(),
                    render_state: Arc::clone(&gui_image_metadata),
                });
                connection_handle.install(ActiveLateGuiConnection {
                    cmd_tx: emacs_comms.cmd_tx,
                    render_waker,
                    render_state: gui_image_metadata,
                    render_thread,
                });
                Ok(())
            }),
        }))
    }
}

/// Whether a GUI host is being installed at startup or onto a running session.
///
/// The two differ in what the evaluator already holds, and getting that wrong
/// ends the session: a startup evaluator is fresh and owns the terminal it
/// bootstrapped, while a daemon joining a display is inside a live command loop
/// that reads the connection and the terminal it already has.
enum GuiHostInstall {
    /// The evaluator is fresh and bootstrapped the graphical terminal.
    Startup,
    /// A connection opened later, joining a session already running.
    Late {
        /// The publisher the session installed. Installing another would
        /// replace the connection the outer command loop reads, and that loop
        /// returns the moment it is replaced.
        input: neovm_core::host_input::HostInputPublisher,
    },
}

/// Prepare the GUI display host and its paired input publisher without yet
/// committing `DisplayHost` onto `evaluator`, so callers can spawn the input
/// bridge before mutating `evaluator.display_host`.
#[allow(clippy::too_many_arguments)]
fn prepare_gui_host(
    evaluator: &mut Context,
    startup: &StartupOptions,
    bootstrap_display: &BootstrapDisplayConfig,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
    emacs_comms: &EmacsComms,
    render_waker: &GuiEventLoopWaker,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: &SharedImageRenderState,
    terminals: RenderLoopTerminals,
    install: GuiHostInstall,
) -> (
    Box<PrimaryWindowDisplayHost>,
    InputPublisher,
    neovm_core::host_input::HostInputPublisher,
    neomacs_display_protocol::GraphicalDisplayIdentity,
) {
    let late = matches!(install, GuiHostInstall::Late { .. });
    // GNU's `x_term_init'/`pgtk_term_init' create an output_x_window/output_pgtk
    // terminal and name it after the display connection (":0", "wayland-0", …),
    // not "initial_terminal". Both halves matter: Elisp that keys off
    // `(terminal-name)` to detect a real display — e.g. indent-bars' theme-reset
    // guard — needs the name, and `frame-initial-p` needs the terminal to say it
    // is not the initial one even on a display with no name to adopt. Read the
    // display the same way the frame's `display` parameter does.
    let BootstrapDisplayKind::Gui { identity, .. } = &bootstrap_display.kind else {
        unreachable!("GUI evaluator requires graphical bootstrap configuration");
    };
    let platform = PlatformHostState::connect(identity);
    if startup.daemon.is_none() {
        evaluator.initialize_graphical_terminal(identity.clone());
        // Seed after loading the image, on its Lisp owner thread. GNU's
        // handle-args can still replace this with an explicit -d/--display.
        evaluator.set_variable("x-display-name", Value::string(identity.terminal_name()));
    }
    let font_display = identity.clone();
    evaluator.set_variable(
        "neomacs--native-window-system",
        Value::symbol(
            bootstrap_display
                .window_system_symbol()
                .unwrap_or_else(gui_window_system_symbol),
        ),
    );
    evaluator.set_variable("dump-mode", Value::NIL);
    // GNU's window-system terminal inits do not measure a line speed, they
    // assert one: `baud_rate = 19200' in `x_term_init' (src/xterm.c:32279) and
    // in `pgtk_term_init' (src/pgtkterm.c:7034). Same place, same constant.
    if startup.daemon.is_none() {
        evaluator.set_variable("baud-rate", Value::fixnum(19200));
    }
    load_neomacs_gui_term_layer(evaluator);
    tracing::info!("GUI evaluator context initialized");
    neomacs_display_protocol::startup_timeline::record(
        neomacs_display_protocol::startup_timeline::StartupMilestone::EvaluatorReady,
    );

    let (resources, preferred_font) = startup.gui.prepare(&invocation_name().to_string_lossy());
    let native_startup = startup_frame::InitialWindowOwner::new(startup_reply);
    let initial_window_publisher = native_startup.publisher();
    let primary_frame = Arc::new(Mutex::new(None));
    let primary_window_size: SharedPrimaryWindowSize = Arc::new(Mutex::new(PrimaryWindowSize {
        width: 0,
        height: 0,
    }));
    // Session setup belongs to a fresh evaluator. A daemon joining a display
    // later already ran it at boot, and running it again mid-session would
    // clear `*Messages*`, reselect `*scratch*`, turn the selected frame back
    // into the initial terminal frame, reset `command-line-args` and
    // `window-system`, and override the user's `menu-bar-mode` and
    // `tool-bar-mode`. Nothing after this block reads the frame it returns.
    if !late {
        let frame_id = bootstrap_gui_startup_terminal(evaluator);
        // Only the startup path reserves a graphical terminal here. A daemon
        // joining a display later retired its reserved slot at boot, and its
        // command loop is already running.
        if startup.daemon.is_some() {
            neovm_core::emacs_core::terminal::pure::retire_unattached_initial_terminal(evaluator)
                .expect("daemon bootstrap reserved the graphical terminal without attached frames");
        }
        seed_gnu_default_gui_chrome_modes(evaluator);
        configure_gnu_startup_state(evaluator, frame_id, startup);
        maybe_install_startup_phase_trace(evaluator);
    }

    // Created before the display host: the image catalog resolves geometry
    // off-thread and must be able to ask for the redisplay that publishes it.
    let input = match install {
        GuiHostInstall::Startup => neovm_core::host_input::HostInputPublisher::install(evaluator),
        GuiHostInstall::Late { input } => input,
    };
    let input_publisher = InputPublisher::new(
        input.clone(),
        InputRoute::gui(Arc::clone(&primary_frame)),
        Arc::clone(&primary_window_size),
        evaluator.quit_requested.clone(),
    );
    let image_redisplay_waker = RedisplayWaker::new(input.clone());
    #[cfg(feature = "neo-term")]
    let terminal_state = TerminalHostState::new(terminals.into_shared());
    #[cfg(not(feature = "neo-term"))]
    let _ = terminals;
    let host = Box::new(PrimaryWindowDisplayHost {
        resources,
        system_fonts: bootstrap_display.font_defaults.system_fonts(),
        tooltip_client: neomacs_display_protocol::tooltip::TooltipClient::new(
            emacs_comms.tooltip_context.clone(),
        ),
        cmd_tx: emacs_comms.cmd_tx.clone(),
        render_waker: Some(render_waker.clone()),
        font_sizing: bootstrap_display.font_sizing(),
        primary_frame: PrimaryFrame::Awaiting,
        gui_startup: Some(GuiStartupParameters {
            display: bootstrap_display.clone(),
            preferred_font,
            initial_window: native_startup,
            publisher: initial_window_publisher,
            primary_frame: Arc::clone(&primary_frame),
            pending_request: None,
            pending_position: None,
            pending_icon: None,
            pending_represented_file: None,
            pending_appearance: None,
            pending_transparent_titlebar: None,
            window_identity: None,
        }),
        native_window_ids: Arc::clone(&emacs_comms.native_window_ids),
        frame_monitors: emacs_comms.frame_monitors.clone(),
        x11_backend: identity.backend() == neomacs_display_protocol::GraphicalBackend::X11,
        last_window_titles: Mutex::new(HashMap::new()),
        last_geometry_hints: Mutex::new(HashMap::new()),
        display_identity: match &bootstrap_display.kind {
            BootstrapDisplayKind::Gui { identity, .. } => Some(identity.clone()),
            BootstrapDisplayKind::Tty { .. } => None,
        },
        font_metrics: None,
        font_entities: FontEntityCatalog::default(),
        primary_window_size: Arc::clone(&primary_window_size),
        image_catalog: Rc::new(AsyncImageCatalog::new(
            emacs_comms.cmd_tx.clone(),
            Some(render_waker.clone()),
            Arc::clone(gui_image_metadata),
            Some(image_redisplay_waker),
            image_decode_client,
        )),
        video: VideoHostState::default(),
        resolved_webkits: Mutex::new(HashMap::new()),
        resolved_surfaces: Mutex::new(ResolvedSurfaceMemo::default()),
        render_capabilities: Arc::clone(&emacs_comms.capabilities),
        frame_opacity: Arc::clone(&emacs_comms.frame_opacity),
        requested_frame_shader: Mutex::new(None),
        #[cfg(feature = "neo-term")]
        terminal_state,
        platform,
    });
    (host, input_publisher, input, font_display)
}

/// Install the GUI display host into `evaluator`. Returns the input publisher,
/// the host input publisher the bridge thread drains, and the display identity
/// the command loop reports font and raster changes against.
#[allow(clippy::too_many_arguments)]
fn install_gui_host(
    evaluator: &mut Context,
    startup: &StartupOptions,
    bootstrap_display: &BootstrapDisplayConfig,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
    emacs_comms: &EmacsComms,
    render_waker: &GuiEventLoopWaker,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: &SharedImageRenderState,
    terminals: RenderLoopTerminals,
    install: GuiHostInstall,
) -> (
    InputPublisher,
    neovm_core::host_input::HostInputPublisher,
    neomacs_display_protocol::GraphicalDisplayIdentity,
) {
    let (host, input_publisher, input, font_display) = prepare_gui_host(
        evaluator,
        startup,
        bootstrap_display,
        startup_reply,
        emacs_comms,
        render_waker,
        image_decode_client,
        gui_image_metadata,
        terminals,
        install,
    );
    evaluator.set_display_host(host);
    evaluator.set_native_menu_bar_refresh_handler(
        neovm_core::emacs_core::menu::native_menu_bar::build_deep_snapshot,
    );
    (input_publisher, input, font_display)
}

/// Carry native input, font changes and raster changes from the render side
/// into Emacs, and keep the publishers alive for as long as it runs. The
/// caller keeps `font_observer`: it owns the sending ends of both change
/// channels, so dropping it stops the native settings owner.
///
/// A connection opened after startup needs the same bridge the startup path
/// runs, so both callers start it through here.
#[allow(clippy::too_many_arguments)]
fn spawn_gui_input_bridge(
    display_input_rx: crossbeam_channel::Receiver<neomacs_display_runtime::thread_comm::InputEvent>,
    mut input_publisher: InputPublisher,
    font_observer: &mut neomacs_display_runtime::font_defaults::FontDefaultsObserver,
    cmd_tx: neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: GuiEventLoopWaker,
    font_display: neomacs_display_protocol::GraphicalDisplayIdentity,
) -> Result<(), String> {
    let mut font_changes = font_observer.take_changes();
    let mut font_render_changes = platform_startup::take_font_render_changes(font_observer);
    let font_render_tx = cmd_tx;
    let font_render_waker = render_waker;
    std::thread::Builder::new()
        .name("input-bridge".to_string())
        .spawn(move || {
            let mut pending_font_render_options = None;
            loop {
                // Both transport queues are bounded. Keep draining native
                // input if the renderer is temporarily unable to accept a
                // preference update; only the latest snapshot is needed.
                if let Some(options) = pending_font_render_options.take() {
                    match font_render_tx.try_send(RenderCommand::Config(
                        ConfigCommand::SetFontRenderOptions(options),
                    )) {
                        Ok(()) => font_render_waker.wake(),
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            pending_font_render_options = Some(options);
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
                    }
                }
                let font_render_retry = if pending_font_render_options.is_some() {
                    crossbeam_channel::after(std::time::Duration::from_millis(10))
                } else {
                    crossbeam_channel::never()
                };
                let event = crossbeam_channel::select! {
                    recv(font_render_retry) -> _ => continue,
                    recv(display_input_rx) -> event => match event {
                        Ok(event) => event,
                        Err(_) => break,
                    },
                    recv(font_changes) -> fonts => {
                        let Ok(fonts) = fonts else {
                            font_changes = crossbeam_channel::never();
                            continue;
                        };
                        match input_publisher.publish_core(
                            neovm_core::keyboard::InputEvent::SystemFontsChanged {
                                fonts,
                                display: font_display.clone(),
                            },
                        ) {
                            Publication::Delivered => {}
                            Publication::ReceiverClosed => break,
                        }
                        continue;
                    }
                    recv(font_render_changes) -> options => {
                        let Ok(options) = options else {
                            font_render_changes = crossbeam_channel::never();
                            continue;
                        };
                        let options = platform_startup::into_desktop_font_render_options(options);
                        if font_display.backend() != neomacs_display_protocol::GraphicalBackend::Wayland {
                            continue;
                        }
                        if font_display.observe_font_render_options(options) {
                            pending_font_render_options = Some(options);
                        }
                        // GNU emits font-render for every relevant settings
                        // signal, even when its effective options are unchanged.
                        match input_publisher.publish_core(
                            neovm_core::keyboard::InputEvent::SystemFontRenderingChanged {
                                display: font_display.clone(),
                            },
                        ) {
                            Publication::Delivered => {}
                            Publication::ReceiverClosed => break,
                        }
                        continue;
                    }
                };
                // Coalesce immediately available consecutive same-frame pointer
                // moves before crossing the evaluator channel while strictly
                // preserving ordering relative to any following non-move event
                // (such as button press/release or key input).
                let mut current = event;
                let mut trailing = None;
                if let neomacs_display_runtime::thread_comm::InputEvent::PositionedPointer(
                    neomacs_display_runtime::thread_comm::PositionedPointerInput {
                        position,
                        action: neomacs_display_runtime::thread_comm::PointerAction::Move { .. },
                        ..
                    },
                ) = &current
                {
                    let target_fid = position.target_frame_id;
                    while let Ok(next) = display_input_rx.try_recv() {
                        match &next {
                            neomacs_display_runtime::thread_comm::InputEvent::PositionedPointer(
                                neomacs_display_runtime::thread_comm::PositionedPointerInput {
                                    position: next_pos,
                                    action:
                                        neomacs_display_runtime::thread_comm::PointerAction::Move {
                                            ..
                                        },
                                    ..
                                },
                            ) if next_pos.target_frame_id == target_fid => current = next,
                            _ => {
                                trailing = Some(next);
                                break;
                            }
                        }
                    }
                }
                match input_publisher.publish_display(&current) {
                    Publication::Delivered => {}
                    Publication::ReceiverClosed => break,
                }
                if let Some(trailing) = trailing {
                    match input_publisher.publish_display(&trailing) {
                        Publication::Delivered => {}
                        Publication::ReceiverClosed => break,
                    }
                }
            }
        })
        .map_err(|error| format!("Failed to spawn input bridge thread: {error}"))?;
    Ok(())
}

/// Install the redisplay that sends frames to one graphical connection's
/// render thread.
///
/// The startup GUI path and a connection a daemon opens later both call this.
/// The daemon's boot redisplay renders only auxiliary terminals, so a late
/// connection that skipped this kept a window that never received a frame.
/// A selected secondary TTY frame (`neomacsclient -t`) still renders through
/// `secondary_ttys`; every other pass publishes to `frame_tx`.
///
/// The snapshot, layout-query and font-driver seams are not part of this: they
/// do not depend on the connection, and a daemon installs them at boot. Idle
/// maintenance is [`install_gui_idle_maintenance`], which the startup path
/// installs after those seams.
///
/// `render_waker` is `None` only in tests, where no render loop runs.
fn install_gui_redisplay(
    evaluator: &mut Context,
    bootstrap_display: &BootstrapDisplayConfig,
    frame_tx: neomacs_display_runtime::thread_comm::FrameSender,
    cmd_tx: &neomacs_display_runtime::thread_comm::RenderCommandSender,
    render_waker: Option<&GuiEventLoopWaker>,
    secondary_ttys: secondary_tty::SecondaryTtyRegistry,
) {
    frame_layout::configure_gui_runtime(
        evaluator,
        bootstrap_display.font_sizing(),
        match &bootstrap_display.kind {
            BootstrapDisplayKind::Gui { identity, .. } => Some(identity.clone()),
            BootstrapDisplayKind::Tty { .. } => None,
        },
    );
    let preview_tx = cmd_tx.clone();
    let preview_waker = render_waker.cloned();
    evaluator.scroll_preview_fn = Some(Box::new(move |eval, frame, window, inputs| {
        let intent = frame_layout::resolved_scroll_preview(eval, frame, window, inputs);
        if let Some(intent) = intent
            && preview_tx
                .try_send(neomacs_display_runtime::thread_comm::RenderCommand::Window(
                    neomacs_display_runtime::thread_comm::WindowCommand::ScrollPreview(intent),
                ))
                .is_ok()
            && let Some(waker) = &preview_waker
        {
            waker.wake();
        }
    }));
    let redisplay_waker = render_waker.cloned();
    let display_thread = std::thread::current().id();
    evaluator.install_frontend_redisplay(move |eval: &mut Context| {
        // A secondary TTY selected on another owner's thread has the same
        // per-thread terminal runtime problem as the primary TTY path.
        if frame_layout::tty_pass_off_display_thread(display_thread)
            && eval
                .frame_manager()
                .selected_frame()
                .is_some_and(|frame| frame.effective_window_system().is_none())
        {
            return neovm_core::emacs_core::eval::RedisplayOutcome::Busy;
        }
        frame_layout::frontend_redisplay_outcome(eval, |eval| {
            if !secondary_ttys.render_selected(eval) {
                publish_gui_frame(eval, &frame_tx, redisplay_waker.as_ref());
            }
        })
    });
}

/// Install idle maintenance that publishes auxiliary scroll coverage to one
/// graphical connection's render thread.
fn install_gui_idle_maintenance(
    evaluator: &mut Context,
    cmd_tx: &neomacs_display_runtime::thread_comm::RenderCommandSender,
    auxiliary_scroll_coverage: &Arc<
        Mutex<
            HashMap<
                neomacs_display_protocol::DisplayFrameId,
                neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
            >,
        >,
    >,
    render_waker: Option<&GuiEventLoopWaker>,
) {
    let aux_tx = cmd_tx.clone();
    let aux_slots = Arc::clone(auxiliary_scroll_coverage);
    let aux_waker = render_waker.cloned();
    frame_layout::install_gui_display_idle_maintenance(evaluator, move |update| {
        match aux_tx.publish_scroll_coverage(&aux_slots, update) {
            Ok(woken) => {
                if woken && let Some(waker) = &aux_waker {
                    waker.wake();
                }
                neomacs_display_runtime::redisplay::AuxiliaryCoverageDelivery::Delivered
            }
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                neomacs_display_runtime::redisplay::AuxiliaryCoverageDelivery::QueueFull
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                neomacs_display_runtime::redisplay::AuxiliaryCoverageDelivery::Disconnected
            }
        }
    });
}

/// Own the Lisp context for the graphical connection's lifetime. Daemons keep
/// their initial terminal state until a client requests a graphical frame.
fn run_gui_evaluator_worker(
    mode: RuntimeMode,
    startup: StartupOptions,
    daemon_notifier: Option<neovm_core::emacs_core::eval::DaemonNotifier>,
    restart_preflight: neovm_core::emacs_core::eval::ProcessRestartPreflight,
    startup_reply: neomacs_display_runtime::render_thread::InitialWindowReply,
    bootstrap_display: BootstrapDisplayConfig,
    mut font_observer: neomacs_display_runtime::font_defaults::FontDefaultsObserver,
    emacs_comms: EmacsComms,
    image_decode_client: neomacs_display_runtime::render_thread::ImageDecodeClient,
    gui_image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
    render_waker: GuiEventLoopWaker,
) -> EvaluatorExit {
    let mut evaluator = create_startup_evaluator_for_mode(mode, &startup);
    evaluator.setup_thread_locals();
    if let Some(options) = &startup.daemon {
        evaluator.configure_daemon(
            options.name.as_deref().map(ForeignBytes::from_os_str),
            daemon_notifier,
        );
    }
    evaluator.configure_restart_preflight(restart_preflight);
    // The native event loop publishes connection metadata before it creates
    // any window. Install it synchronously so init.el can query the display
    // even before the command loop starts draining native input events.
    prime_initial_monitor_snapshot(&shared_monitors);
    reset_terminal_host();
    reset_terminal_runtime();
    let (input_publisher, input, font_display) = install_gui_host(
        &mut evaluator,
        &startup,
        &bootstrap_display,
        startup_reply,
        &emacs_comms,
        &render_waker,
        image_decode_client,
        &gui_image_metadata,
        shared_terminals,
        GuiHostInstall::Startup,
    );
    // Keep MainThreadCooperative module finalizers (`user_ptr` and
    // `module_function`) dispatched onto OS Thread 0 for the full GUI worker
    // lifetime, restoring the previous hook automatically on exit/unwind.
    let _main_thread_finalizer_guard = neovm_core::install_main_thread_finalizer_dispatcher(
        Arc::new(GuiMainThreadFinalizerDispatcher {
            executor: Arc::new(RenderLoopMainThreadExecutor {
                cmd_tx: emacs_comms.cmd_tx.clone(),
                render_waker: render_waker.clone(),
                render_state: gui_image_metadata.clone(),
            }),
        }),
    );
    let secondary_ttys = secondary_tty::SecondaryTtyRegistry::default();
    let secondary_input_tx = input;
    let secondary_quit_requested = evaluator.quit_requested.clone();
    spawn_gui_input_bridge(
        emacs_comms.input_rx,
        input_publisher,
        &mut font_observer,
        emacs_comms.cmd_tx.clone(),
        render_waker.clone(),
        font_display,
    )
    .expect("Failed to spawn input bridge thread");

    evaluator.init_input_system();
    evaluator.set_tty_frame_host_factory(Box::new(secondary_tty::SecondaryTtyFactory::new(
        secondary_ttys.clone(),
        secondary_input_tx,
        secondary_quit_requested,
    )));
    install_diagnostics_eval_hooks(&mut evaluator);

    install_gui_redisplay(
        &mut evaluator,
        &bootstrap_display,
        emacs_comms.frame_tx,
        &emacs_comms.cmd_tx,
        Some(&render_waker),
        secondary_ttys.clone(),
    );
    frame_layout::install_frame_snapshot_fn(&mut evaluator);
    frame_layout::install_window_layout_query_fn(&mut evaluator);
    frame_layout::install_font_driver(&mut evaluator);
    install_gui_idle_maintenance(
        &mut evaluator,
        &emacs_comms.cmd_tx,
        &emacs_comms.auxiliary_scroll_coverage,
        Some(&render_waker),
    );
    // Lisp's frame-initialize will create the first GUI frame. Publishing the
    // startup terminal as a GUI scene would expose the same premature frame.

    evaluator
        .buffer_manager_view_mut()
        .append_undo_list_boundary_to_current();

    // R2-C3: native-from-call-1 — mark the AOT preload members before first
    // dispatch, and before `after-pdump-load-hook`: the marks trust the
    // manifest's per-name hashes, which describe the image as dumped.
    maybe_prepopulate_aot(mode, &evaluator);
    prepare_first_recursive_edit(&mut evaluator);
    tracing::info!("Entering GNU command loop on GUI evaluator worker...");
    mark_jit_command_loop_entry();
    let exit_status = neovm_core::emacs_core::keyboard::recursive_edit(&mut evaluator);
    // Stop/join the native settings owner on every normal shutdown, before
    // the evaluator is deliberately retained for process exit. Unwinding and
    // failed startup also drop this guard.
    drop(font_observer);
    if exit_status.is_ok() {
        tracing::info!("Command loop exited normally");
    } else {
        tracing::warn!("Command loop exited with error");
    }

    tracing::info!("GUI evaluator shutting down render loop...");
    // Drop PrimaryWindowDisplayHost (and its InitialWindowOwner) before
    // `leak_evaluator_for_process_exit`, so a daemon exiting before opening
    // its first GUI frame disconnects the handshake cleanly.
    evaluator.clear_display_host();
    let _ = emacs_comms
        .cmd_tx
        .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown));
    render_waker.wake();

    // The JIT's final report (same thread and placement rules as the
    // drain below). No-op unless a JIT report knob is set.
    maybe_report_jit_stats(&evaluator);

    // R2 increment C: persist this session's proven-hot JIT leaves before exit
    // (Context still alive on this eval thread; runs BEFORE the shutdown-request
    // early return so it fires on kill-emacs too). No-op unless NEOVM_AOT_PGO set.
    if startup.daemon.is_none() {
        maybe_drain_aot_pgo(mode, &mut evaluator);
    }

    if let Some(request) = evaluator.shutdown_request() {
        if startup.daemon.is_some() {
            secondary_ttys.close_all();
        }
        let exit = EvaluatorExit {
            exit_code: request.exit_code,
            restart: request.restart,
        };
        leak_evaluator_for_process_exit(evaluator);
        return exit;
    }

    leak_evaluator_for_process_exit(evaluator);
    EvaluatorExit::OK
}

/// Assemble a diagnostics metrics snapshot from the live producers.
///
/// Reads only process-global published atomics (frame scheduling + GC), so it
/// is safe to call from the diagnostics thread with no VM access.
fn build_metrics_snapshot() -> neomacs_diagnostics::MetricsSnapshot {
    use neomacs_diagnostics::metrics::{FrameMetrics, GcMetrics, WindowFrameMetrics};

    let f = neomacs_display_runtime::frame_metrics_snapshot();
    let g = neovm_core::emacs_core::gc_stats::snapshot();
    // Per-native-window demand attribution plus the process-wide union of
    // active reasons (design doc, Observability).
    let per_window = neomacs_display_runtime::window_frame_metrics_snapshot();
    let active_union: std::collections::BTreeSet<&str> = per_window
        .iter()
        .flat_map(|w| w.active_reasons.iter().copied())
        .collect();
    let windows = per_window
        .iter()
        .map(|w| {
            (
                w.window,
                WindowFrameMetrics {
                    active_reasons: w.active_reasons.iter().map(|r| (*r).to_owned()).collect(),
                    demand_reasons: neomacs_display_runtime::DEMAND_REASON_NAMES
                        .iter()
                        .zip(w.demand_reasons.iter())
                        .filter(|(_, count)| **count > 0)
                        .map(|(name, count)| ((*name).to_owned(), *count))
                        .collect(),
                },
            )
        })
        .collect();

    neomacs_diagnostics::MetricsSnapshot {
        frame: FrameMetrics {
            presents: f.presents,
            scene_commits: f.scene_commits,
            wakeups: f.wakeups,
            deadline_serviced_redraws: f.deadline_serviced_redraws,
            last_commit_to_present_us: f.last_commit_to_present_us,
            max_commit_to_present_us: f.max_commit_to_present_us,
            frame_p50_us: neomacs_diagnostics::metrics::percentile_from_buckets(
                &f.frame_time_buckets,
                &neomacs_display_runtime::FRAME_TIME_BUCKET_UPPER_US,
                0.50,
            ),
            frame_p95_us: neomacs_diagnostics::metrics::percentile_from_buckets(
                &f.frame_time_buckets,
                &neomacs_display_runtime::FRAME_TIME_BUCKET_UPPER_US,
                0.95,
            ),
            frame_p99_us: neomacs_diagnostics::metrics::percentile_from_buckets(
                &f.frame_time_buckets,
                &neomacs_display_runtime::FRAME_TIME_BUCKET_UPPER_US,
                0.99,
            ),
            composite_only_frames: f.composite_only_frames,
            retained_static_builds: f.retained_static_builds,
            root_glyph_passes: f.root_glyph_passes,
            retained_composite_queue_submits: f.retained_composite_queue_submits,
            demand_reasons: neomacs_display_runtime::DEMAND_REASON_NAMES
                .iter()
                .zip(f.demand_reasons.iter())
                .map(|(name, count)| ((*name).to_owned(), *count))
                .collect(),
            unattributed_presents: f.unattributed_present_attempts,
            active_reasons: active_union.iter().map(|r| (*r).to_owned()).collect(),
            windows,
        },
        gc: GcMetrics {
            collections: g.collections,
            live_bytes: g.live_bytes,
            total_allocated_bytes: g.total_allocated_bytes,
            cons_cells: g.cons_cells,
            strings: g.strings,
            vector_cells: g.vector_cells,
        },
    }
}

/// Reply timeout for a diagnostics profile-capture round-trip to the Lisp
/// thread. Bounds the wait so a stuck editor yields a 503, never a hang.
const DIAG_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// The eval-thread task Receiver, published for whichever Context path (GUI
/// worker or TTY) boots. Taken once by that path via `init_eval_task_system`.
static DIAG_TASK_RX: std::sync::Mutex<
    Option<crossbeam_channel::Receiver<neovm_core::emacs_core::eval::EvalThreadTask>>,
> = std::sync::Mutex::new(None);

/// The Lisp thread's wait notifier, so the diagnostics thread can wake it after
/// queueing a task. It can be absent only when the platform poller could not
/// be created; [`ensure_diag_notifier`] also retries publication from tasks
/// that run on the Lisp thread.
static DIAG_NOTIFIER: std::sync::OnceLock<neovm_core::emacs_core::process::WaitNotifier> =
    std::sync::OnceLock::new();

/// Set once an interactive Context has installed the eval-task channel, so the
/// diagnostics server knows a capture can be serviced. Decoupled from
/// `DIAG_NOTIFIER` because the notifier may not exist yet (see above); a queued
/// task is still drained at the next `read_char` iteration (timer/input),
/// so an active editor is profilable even before the notifier is published.
static DIAG_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Wake the Lisp thread if its notifier has been published (best-effort — an
/// active editor also drains queued tasks on its next loop iteration).
fn diag_wake_lisp() {
    if let Some(notifier) = DIAG_NOTIFIER.get()
        && let Err(error) = notifier.notify()
    {
        tracing::warn!(%error, "diagnostics task failed to wake evaluator");
    }
}

/// Publish the Context's wait notifier if available and not yet set. Called from
/// task closures, which run on the Lisp thread during `recursive_edit`.
fn ensure_diag_notifier(ctx: &Context) {
    if DIAG_NOTIFIER.get().is_none()
        && let Some(notifier) = ctx.wait_notifier()
    {
        let _ = DIAG_NOTIFIER.set(notifier);
    }
}

/// Hand this Context the eval-thread task channel and (best-effort) publish its
/// wait notifier, so the diagnostics server can drive on-demand profile
/// captures. Called from each interactive Context path right after the input
/// system is initialized. The channel Receiver is inert if diagnostics is off.
fn install_diagnostics_eval_hooks(evaluator: &mut Context) {
    if let Some(notifier) = evaluator.wait_notifier() {
        let _ = DIAG_NOTIFIER.set(notifier);
    }
    if let Some(rx) = DIAG_TASK_RX.lock().unwrap().take() {
        evaluator.init_eval_task_system(rx);
    }
    DIAG_INSTALLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Bridges diagnostics profile requests onto the Lisp thread: queue an
/// [`neovm_core::emacs_core::eval::EvalThreadTask`] and wake the Lisp thread,
/// which services it at its next safe point.
struct DiagProfileCtrl {
    task_tx: crossbeam_channel::Sender<neovm_core::emacs_core::eval::EvalThreadTask>,
}

impl neomacs_diagnostics::ProfileController for DiagProfileCtrl {
    fn is_live(&self) -> bool {
        DIAG_INSTALLED.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn start(&self, interval_ns: u64) -> Result<bool, String> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.task_tx
            .send(Box::new(move |ctx: &mut Context| {
                ensure_diag_notifier(ctx);
                let started = ctx.diagnostics_cpu_profile_start(interval_ns);
                let _ = reply_tx.send(started);
            }))
            .map_err(|_| "eval task channel closed".to_string())?;
        diag_wake_lisp();
        reply_rx
            .recv_timeout(DIAG_REPLY_TIMEOUT)
            .map_err(|_| "start timed out".to_string())
    }

    fn stop_and_fold(&self) -> Result<String, String> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.task_tx
            .send(Box::new(move |ctx: &mut Context| {
                ensure_diag_notifier(ctx);
                let folded = ctx.diagnostics_cpu_profile_stop_fold();
                let _ = reply_tx.send(folded);
            }))
            .map_err(|_| "eval task channel closed".to_string())?;
        diag_wake_lisp();
        reply_rx
            .recv_timeout(DIAG_REPLY_TIMEOUT)
            .map_err(|_| "capture timed out".to_string())
    }

    fn abort(&self) {
        let _ = self.task_tx.send(Box::new(|ctx: &mut Context| {
            ensure_diag_notifier(ctx);
            ctx.diagnostics_cpu_profile_abort();
        }));
        diag_wake_lisp();
    }
}

/// Start the diagnostics HTTP server if `NEOMACS_DIAGNOSTICS_PORT` names a valid
/// TCP port. Off by default. Best-effort: any failure is logged and ignored so
/// diagnostics never blocks editor startup. `task_tx` is dropped here when
/// disabled, leaving the eval-thread channel inert.
fn maybe_start_diagnostics(
    task_tx: crossbeam_channel::Sender<neovm_core::emacs_core::eval::EvalThreadTask>,
) {
    let Ok(raw) = std::env::var("NEOMACS_DIAGNOSTICS_PORT") else {
        return;
    };
    let Some(port) = neomacs_diagnostics::port_from_str(&raw) else {
        tracing::error!("NEOMACS_DIAGNOSTICS_PORT={raw:?} is not a valid TCP port; ignoring");
        return;
    };
    let provider = std::sync::Arc::new(build_metrics_snapshot);
    let controller: std::sync::Arc<dyn neomacs_diagnostics::ProfileController> =
        std::sync::Arc::new(DiagProfileCtrl { task_tx });
    match neomacs_diagnostics::spawn(
        neomacs_diagnostics::DiagnosticsConfig { port },
        provider,
        Some(controller),
    ) {
        Ok(_handle) => tracing::info!("neomacs diagnostics enabled on 127.0.0.1:{port}"),
        Err(e) => tracing::error!("failed to start diagnostics server: {e}"),
    }
}

/// Bootstrap the requested runtime and retain native hosting when graphical
/// clients may need it, independently of the initial Lisp frame's frontend.
///
fn should_configure_webview_before_threads(mode: RuntimeMode, startup: &StartupOptions) -> bool {
    mode == RuntimeMode::FinalRun
        && !startup.noninteractive
        && (startup.frontend == FrontendKind::Gui || startup.daemon.is_some())
}

/// Whether this start discovers the system font catalog on a background
/// thread once the GUI connection is open. A GUI start measures fonts as soon
/// as Lisp builds its first frame, so the catalog's discovery would otherwise
/// sit on the evaluator thread. `parse_startup_options` gives batch, script
/// and daemon starts the TTY frontend; those, like `-nw`, may never need a
/// font catalog and discover it only on first use.
fn should_discover_font_catalog_ahead(mode: RuntimeMode, startup: &StartupOptions) -> bool {
    mode == RuntimeMode::FinalRun && startup.frontend == FrontendKind::Gui
}

/// Whether this start runs unthrottled until its first frame. A GUI start has
/// no window for Windows to classify it by until Lisp creates the first frame,
/// so the system would treat the dump load and init files as background work
/// (`StartupExecutionSpeed`). Batch, script and daemon starts get the TTY
/// frontend from `parse_startup_options` and keep the system's policy, as
/// does `-nw`, which runs under its terminal's window.
fn should_claim_startup_execution_speed(mode: RuntimeMode, startup: &StartupOptions) -> bool {
    mode == RuntimeMode::FinalRun && startup.frontend == FrontendKind::Gui
}

/// Entrypoint for the Neomacs binary.
///
/// # Safety
/// The caller must invoke this from process entry while the process is still
/// single-threaded (required by `std::env::set_var`,
/// `neomacs_webview::configure_before_threads`, and `daemon::prepare`'s
/// `std::env::remove_var` / `libc::fork`).
pub unsafe fn run(mode: RuntimeMode) {
    let process_started_at = Instant::now();
    neomacs_display_protocol::startup_timeline::record(
        neomacs_display_protocol::startup_timeline::StartupMilestone::ProcessEntered,
    );
    let process_args = std::env::args_os().collect::<Vec<_>>();

    // Always enable full backtraces for debugging low-level runtime crashes.
    if std::env::var("RUST_BACKTRACE").is_err() {
        unsafe {
            std::env::set_var("RUST_BACKTRACE", "1");
        }
    }

    // Raise RLIMIT_STACK before anything deep runs. Deep Elisp evaluation
    // chains (startup.el → normal-top-level → command-line → init → Doom
    // hooks) recurse on the native stack here and exhaust the usual 8 MB.
    //
    // GNU also raises it in main(), but computes its target rather than
    // choosing one: `emacs_re_max_failures * ratio + extra`, rounded to a page
    // and sized for regex-emacs.c's backtrack stack (src/emacs.c:1563-1623),
    // which is 9788 KiB on this machine against the 128 MiB below. That is a
    // deliberately different policy, and it is OBSERVABLE from Lisp, so it is
    // written down here rather than left to be rediscovered: glibc derives
    // `_SC_ARG_MAX` from RLIMIT_STACK as `MAX (131072, MIN (stack / 4, 6 MiB))`,
    // and `syms_of_callproc` initializes `command-line-max-length` to
    // `sysconf (_SC_ARG_MAX) / 4` (src/callproc.c:2246-2252) AFTER this point
    // in GNU's own startup (src/emacs.c:2172). 128 MiB (127 MiB where the
    // address space caps it, see `increase_stack_limit`) lands on glibc's 6 MiB
    // cap, so that variable reads 1572864 here where GNU reads 626432 -- one
    // declaration, two stack policies. Both numbers are correct reports of the
    // editor that produced them; see ledger entry 168 item 2, and
    // `oracle_command_line_max_length_is_derived_from_this_editors_stack_rlimit`,
    // which pins the derivation rather than either number.
    increase_stack_limit();

    // Initialize the C library locale from the environment (GNU emacs.c main()
    // calls `setlocale (LC_ALL, "")` + `fixup_locale ()`). This makes
    // locale-aware C-library facilities — notably `wcscoll`/`towlower` behind
    // `string-collate-lessp`/`string-collate-equalp` — honor the user's
    // collation locale instead of defaulting to the "C" (code-point) locale.
    initialize_system_locale();

    // Preserve the inherited `SIGTTOU` disposition, matching GNU Emacs 31.1
    // (GNU never sets `SIGTTOU` to `SIG_IGN`; `src/sysdep.c:924-960` and
    // `src/term.c:4354-4356,4485-4489` only temporarily block `SIGTTOU` with
    // `pthread_sigmask` around `tcsetpgrp`, `TIOCNOTTY`, and `tgetent`).
    // Issue #132 originally ignored `SIGTTOU` globally while children only
    // called `setpgid(0, 0)`, which leaked `SIGTTOU = SIG_IGN` to every pipe
    // and PTY subprocess; children now call `setsid()` in
    // `callproc::isolate_child_command` and `neomacs-terminfo` blocks
    // `SIGTTOU` around `tgetent`/`setupterm`.

    // Handle --help / --version with no logging side effects (so e.g.
    // `NEOMACS_LOG_TO_FILE=1 neomacs --help` does not create a stray
    // neomacs-{pid}.log file).
    if let Some(action) = classify_early_cli_action(process_args.iter().cloned()) {
        match action {
            EarlyCliAction::PrintHelp { program } => {
                print!("{}", render_help_text(&program));
            }
            EarlyCliAction::PrintVersion => {
                print!("{}", render_version_text());
            }
            EarlyCliAction::PrintFingerprint => {
                print!("{}", render_fingerprint_text());
            }
        }
        return;
    }

    // Internal build-tool mode: materialize `etc/DOC` from the compiled-in
    // GNU 31.1 section index and docstring tables without booting Lisp.
    match parse_write_doc_file_args(process_args.iter().cloned()) {
        Ok(Some(doc_path)) => {
            if let Err(err) = neovm_core::emacs_core::doc_file::write_etc_doc_if_changed(&doc_path)
            {
                eprintln!("neomacs: failed to write {}: {err}", doc_path.display());
                std::process::exit(1);
            }
            return;
        }
        Ok(None) => {}
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }

    // Internal test-harness mode: pre-boot pdump once and serve isolated batch
    // evaluations via single-threaded `fork()` before spawning any background
    // threads (text_huge_pages, logging file workers, diagnostics).
    match parse_batch_zygote_args(process_args.iter().cloned()) {
        Ok(Some((socket_path, dump_file_override))) => {
            zygote::run_batch_zygote(&socket_path, mode, dump_file_override.as_deref());
        }
        Ok(None) => {}
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }

    // Parse argv before initializing tracing so we know whether this is a
    // GUI or TTY run — logging policy differs between the two (under TTY
    // any tracing output would smash the alt-screen redisplay engine).
    // `parse_startup_options` emits no tracing events, so delaying init
    // past it costs no diagnostics.
    let launch_directory = platform_startup::LaunchDirectory::capture();
    let restart_plan =
        process_restart::ProcessRestartPlan::capture(&process_args, &launch_directory);
    let invocation = daemon::Invocation::new(&process_args, &launch_directory);
    let mut startup = parse_startup_options_with_launch_dir(
        process_args.iter().cloned(),
        launch_directory.as_path().map(Path::to_path_buf),
    )
    .unwrap_or_else(|message| {
        eprintln!("{message}");
        std::process::exit(1);
    });
    let startup_execution_speed = should_claim_startup_execution_speed(mode, &startup)
        .then(neomacs_display_runtime::startup_execution_speed::StartupExecutionSpeed::claim)
        .flatten();

    // Export WPE DRM render-node overrides only for interactive GUI or daemon
    // sessions (never for --batch, -nw, or build-time temacs/bootstrap runs,
    // which must not leak WPE_DRM_* into Lisp `getenv` or subprocesses).
    // Runs before `daemon::prepare` and `text_huge_pages` so the process is
    // still single-threaded and a forked daemon inherits the chosen node.
    if should_configure_webview_before_threads(mode, &startup) {
        // SAFETY: `run`'s caller guarantees the process is single-threaded,
        // and no threads or forks have occurred in `run` yet.
        unsafe { neomacs_webview::configure_before_threads() };
    }

    // Apply an explicit CLI `-d`/`--display` target before any background
    // threads spawn (`text_huge_pages`, tracing) so winit's `XOpenDisplay(NULL)`
    // / Wayland socket lookup and X11 DPI/geometry helpers see the requested
    // display.
    // SAFETY: `run`'s caller guarantees the process is single-threaded,
    // and no threads or forks have occurred in `run` yet.
    let explicit_display_request = unsafe {
        platform_startup::apply_explicit_display_before_threads(
            mode == RuntimeMode::FinalRun && startup.frontend == FrontendKind::Gui,
            startup.explicit_display.as_deref(),
        )
    };

    // Fork before tracing, display, evaluator, or worker threads exist. The
    // original invocation exits only when Lisp calls daemon-initialized.
    // SAFETY: `run`'s caller guarantees the process is single-threaded, and no
    // threads have been spawned in `run` yet.
    let daemon_notifier = unsafe { daemon::prepare(startup.daemon.as_ref(), &invocation) }
        .unwrap_or_else(|error| {
            eprintln!("neomacs: {error}");
            std::process::exit(1);
        });

    // After `daemon::prepare`, so a re-executed command starts where the
    // original one did, and before any background threads spawn (required by
    // `enter_start_directory` absolutizing a relative `NEOMACS_RUNTIME_ROOT`).
    let start_directory_transition = if mode == RuntimeMode::FinalRun {
        // SAFETY: `run`'s caller guarantees the process is single-threaded, and
        // no threads have been spawned in `run` yet.
        unsafe {
            platform_startup::enter_start_directory(
                startup.start_directory,
                &launch_directory,
                startup.dump_file_override.as_mut(),
            )
        }
    } else {
        platform_startup::StartDirectoryTransition::Stayed
    };

    // Collapse after daemon::prepare so the post-fork serving process benefits;
    // the pre-fork parent would waste it. --help/--version already exited, so
    // they never spawn this thread. Running before tracing initialization adds
    // no subscriber-ordering constraint. The background thread keeps collapse
    // off the startup critical path (measured 1.4–3.1 ms warm, 43–105 ms cold
    // once per binary per boot; tmp/t12/DESIGN.md).
    platform_startup::start_text_huge_pages_collapse();

    // GNU parses `--no-site-lisp` (and `-Q` / `-x`) into a C global that
    // `init_lread` reads while it builds `load-path` (src/emacs.c:2126,
    // src/lread.c:5514).  neovm-core never sees argv, so hand it the
    // decision here, before any runtime image is activated and derives
    // `load-path` from it.
    neovm_core::emacs_core::load::set_no_site_lisp(startup.no_site_lisp);
    neovm_core::emacs_core::load::set_load_path_subdir_policy(if mode == RuntimeMode::FinalRun {
        neovm_core::emacs_core::load::LoadPathSubdirPolicy::DeferToSubdirsEl
    } else {
        neovm_core::emacs_core::load::LoadPathSubdirPolicy::IncludeBootstrapSubdirs
    });

    // Initialize tracing with a writer target appropriate to the
    // binary:
    //
    // - `neomacs-temacs` (RuntimeMode::Raw) and `bootstrap-neomacs`
    //   (RuntimeMode::BootstrapUse) are build-time utilities whose
    //   stdout is captured by the xtask driver — they MUST log to
    //   stdout so the build log shows what they are doing. Frontend
    //   is always `Tty` for them (they run with --batch), but they
    //   have no TUI redisplay engine fighting for the pty, so
    //   stdout logging is safe and useful.
    //
    // - `neomacs` (RuntimeMode::FinalRun) is the user-facing binary.
    //   Under a GUI frontend, stdout is captured to a file by the
    //   calling shell (e.g. `> /tmp/neomacs-gui.log 2>&1`), so
    //   LogTarget::Stdout is fine. Under a TTY frontend (`-nw`,
    //   `--batch`), stdout is the alt-screen pty the redisplay
    //   engine is drawing into, so LogTarget::File routes tracing
    //   to a file instead.
    //
    // In all cases `NEOMACS_LOG_FILE=<path>` overrides the file path
    // (and, for LogTarget::Stdout, also adds a file layer alongside
    // stdout).
    let log_target = match mode {
        RuntimeMode::Raw | RuntimeMode::BootstrapUse => neovm_core::logging::LogTarget::Stdout,
        RuntimeMode::FinalRun => match startup.frontend {
            FrontendKind::Gui => neovm_core::logging::LogTarget::Stdout,
            FrontendKind::Tty => neovm_core::logging::LogTarget::File,
        },
    };
    let _logging_guard = neovm_core::logging::init_with_log_directory(
        log_target,
        start_directory_transition.log_directory(),
    );
    neovm_core::emacs_core::keyboard::initialize_termination_signals(startup.noninteractive);

    if mode == RuntimeMode::Raw
        && let Some(temacs_mode) = startup.temacs_mode
    {
        run_temacs_dump_mode(temacs_mode, &startup);
        return;
    }

    tracing::info!(
        "{} {} starting (pure Rust, backend={}, pid={}, mode={:?}, image={:?})",
        mode.binary_name(),
        neomacs_display_runtime::VERSION,
        neomacs_display_runtime::CORE_BACKEND,
        std::process::id(),
        mode,
        mode.dump_image_kind()
    );
    tracing::info!("Startup frontend: {:?}", startup.frontend);
    if let Some(device) = startup.terminal_device.as_deref() {
        tracing::warn!(
            "terminal device {:?} requested; using current tty until explicit device handoff lands",
            device
        );
    }

    let interactivity =
        Interactivity::from_noninteractive(startup.noninteractive || startup.daemon.is_some());
    // Daemons still bootstrap an initial TTY frame. Plan daemon graphical
    // hosting once here: a daemon that can only host graphics from startup (an
    // inherited WAYLAND_SOCKET, which cannot be deferred, or a platform without
    // late connections) retains native hosting on the OS main thread; a Linux
    // daemon otherwise opens no display until a frame asks for one, as GNU
    // daemons do, because a process has one winit event loop and a connection
    // opened here would refuse every later display, including one a compositor
    // hosted in this process publishes after startup.
    let daemon_gui_plan = if startup.daemon.is_some() && !startup.noninteractive {
        neomacs_display_runtime::display_identity::plan_daemon_gui_hosting()
    } else {
        neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::HeadlessOnly
    };
    let gui_connection = if startup.frontend == FrontendKind::Gui {
        let system_name = graphical_system_name();
        Some(
            match neomacs_display_runtime::render_thread::open_gui_connection_host_with_display(
                &system_name,
                explicit_display_request.as_ref(),
            ) {
                Ok(host) => match finish_gui_connection(interactivity, &host) {
                    Ok(setup) => (host, setup),
                    Err(error) => {
                        eprintln!("neomacs: {error}");
                        std::process::exit(1);
                    }
                },
                Err(error) => {
                    eprintln!("neomacs: {error}");
                    std::process::exit(1);
                }
            },
        )
    } else {
        match daemon_gui_plan {
            neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::OpenAtStartup => {
                let system_name = graphical_system_name();
                match neomacs_display_runtime::render_thread::open_gui_connection_host(&system_name)
                {
                    Ok(host) => match finish_gui_connection(interactivity, &host) {
                        Ok(setup) => Some((host, setup)),
                        Err(error) => {
                            // An unavailable inherited display must not prevent ordinary
                            // daemon startup or its TTY/evaluation clients.
                            tracing::warn!(%error, "daemon continuing without graphical hosting");
                            None
                        }
                    },
                    Err(error) => {
                        tracing::warn!(%error, "daemon continuing without graphical hosting");
                        None
                    }
                }
            }
            neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
            | neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::HeadlessOnly => None,
        }
    };
    // Optional localhost performance diagnostics server (off unless
    // NEOMACS_DIAGNOSTICS_PORT is set). Started before the GUI/TTY fork; the
    // eval-thread task channel's Receiver is published for whichever Context
    // path boots (see install_diagnostics_eval_hooks), so on-demand profile
    // captures can reach the Lisp thread.
    let (diag_task_tx, diag_task_rx) =
        crossbeam_channel::unbounded::<neovm_core::emacs_core::eval::EvalThreadTask>();
    *DIAG_TASK_RX.lock().unwrap() = Some(diag_task_rx);
    maybe_start_diagnostics(diag_task_tx);

    if let Some((host, setup)) = gui_connection {
        run_gui_main_thread(
            neomacs_display_runtime::render_thread::take_gui_event_loop(host),
            mode,
            startup,
            daemon_notifier,
            setup.display,
            setup.font_observer,
            startup_execution_speed,
            restart_plan,
        );
        log_clean_process_exit(process_started_at, &process_args);
        return;
    }
    // No GUI connection: the session has no first frame to end the claim.
    drop(startup_execution_speed);

    debug_assert_eq!(startup.frontend, FrontendKind::Tty);

    if startup.noninteractive && startup.daemon.is_none() {
        let evaluator = create_startup_evaluator_for_mode(mode, &startup);
        let exit_code = run_tty_batch_evaluator(
            evaluator,
            mode,
            &startup,
            process_started_at,
            &process_args,
            restart_plan,
        );
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return;
    }

    let session = TerminalSession {
        mode,
        startup,
        daemon_notifier,
        daemon_gui_plan,
        process_started_at,
        process_args,
        restart_plan,
    };
    let terminal_exit = if session.startup.daemon.is_some() {
        RenderLoopHost::run_session(move |host| {
            let exit = run_terminal_session(session, Some(host));
            // A stalled render loop may hold the process's first thread, which
            // could then never see the session end. Execute any pending
            // restart (or leave immediately) from here instead.
            if exit.exit_disposition == ProcessExitDisposition::BypassForeignFinalizers {
                if let Some(restart) = exit.restart {
                    restart
                        .plan
                        .execute_or_log_failure(restart.session, exit.exit_disposition);
                }
                exit_cancelled_gui_startup(exit.exit_code);
            }
            exit
        })
    } else {
        run_terminal_session(session, None)
    };
    if let Some(restart) = terminal_exit.restart {
        restart
            .plan
            .execute_or_log_failure(restart.session, terminal_exit.exit_disposition);
    }
    finish_process_exit(terminal_exit.exit_code, terminal_exit.exit_disposition);
}

/// A session without a graphical connection of its own: a terminal, or a
/// daemon whose connection opens later.
struct TerminalSession {
    mode: RuntimeMode,
    startup: StartupOptions,
    daemon_notifier: Option<neovm_core::emacs_core::eval::DaemonNotifier>,
    daemon_gui_plan: neomacs_display_runtime::display_identity::DaemonGuiHostingPlan,
    process_started_at: Instant,
    process_args: Vec<std::ffi::OsString>,
    restart_plan: process_restart::ProcessRestartPlan,
}

struct PendingProcessRestart {
    plan: process_restart::ProcessRestartPlan,
    session: process_restart::RestartSessionKind,
}

struct TerminalSessionExit {
    exit_code: i32,
    exit_disposition: ProcessExitDisposition,
    restart: Option<PendingProcessRestart>,
}

/// Run Lisp on the calling thread until the session ends, and return how
/// the process should exit.
fn run_terminal_session(
    session: TerminalSession,
    render_loop_host: Option<RenderLoopHost>,
) -> TerminalSessionExit {
    let TerminalSession {
        mode,
        startup,
        daemon_notifier,
        daemon_gui_plan,
        process_started_at,
        process_args,
        restart_plan,
    } = session;
    #[cfg(target_os = "macos")]
    let _finalizer_guard = match &render_loop_host {
        Some(RenderLoopHost::MainThread(_)) => {
            let executor = Arc::new(render_loop_host::main_thread::MainRunLoopExecutor);
            neovm_core::emacs_core::dynamic_module::install_hostless_main_thread_executor(
                executor.clone(),
            );
            Some(neovm_core::install_main_thread_finalizer_dispatcher(
                Arc::new(GuiMainThreadFinalizerDispatcher { executor }),
            ))
        }
        _ => None,
    };
    let interactivity =
        Interactivity::from_noninteractive(startup.noninteractive || startup.daemon.is_some());
    let bootstrap_display = bootstrap_tty_display_config(interactivity);
    let (width, height) =
        startup_dimensions_for_tty(startup.noninteractive, startup.daemon.is_some());

    // 2. Initialize the evaluator from the canonical bootstrap surface.
    //    GNU loads the dumped bootstrap image here, then lets the outer
    //    command loop evaluate `top-level`/`normal-top-level`.
    let mut evaluator = create_startup_evaluator_for_mode(mode, &startup);

    evaluator.setup_thread_locals();
    if let Some(options) = &startup.daemon {
        evaluator.configure_daemon(
            options.name.as_deref().map(ForeignBytes::from_os_str),
            daemon_notifier,
        );
    }
    evaluator.configure_restart_preflight(restart_plan.preflight());
    if tty_init::should_enable_live_tty_io(&startup) {
        reset_terminal_host();
        configure_terminal_runtime(tty_init::detect_tty_runtime(&startup));
        // Root `make-terminal-frame` re-reads this terminal's winsize
        // (`frame.c:1861`). The query lives on the initial terminal's
        // record. The same function may be installed again; a different
        // one is refused. The initial frame keeps the size startup stored.
        if let Err(error) = set_initial_terminal_winsize_query(tty_init::initial_tty_winsize_cells)
        {
            tracing::error!("initial terminal winsize query refused: {error:?}");
        }
        // GNU `init_sys_modes' (src/sysdep.c:1130) publishes the terminal's
        // ERASE character here, read from the termios it saved before touching
        // the terminal modes. Do the same while stdout is still cooked and
        // `tty_init_terminal' has not entered raw mode, so the value describes
        // the user's stty setting. `normal-erase-is-backspace-setup-frame'
        // (lisp/simple.el) reads it during startup to decide whether Backspace
        // deletes or opens the help prefix.
        evaluator.set_variable(
            "tty-erase-char",
            tty_init::tty_erase_char_value(tty_init::detect_tty_erase_char()),
        );
        // GNU `init_tty' calls `init_baud_rate (fileno (tty->input))'
        // (src/term.c:4755) while setting the terminal up, which is the only
        // thing that ever writes the `baud-rate' DEFVAR_INT on a tty. Read the
        // line speed here, from the same still-cooked stdin the ERASE character
        // came from. Under `--batch' GNU creates no tty terminal at all, so
        // this must NOT run there -- `baud-rate' stays at the 0 the bootstrap
        // seeded, which is what GNU reports.
        evaluator.set_variable("baud-rate", Value::fixnum(tty_init::detect_baud_rate()));
        platform_startup::initialize_tty_platform_state(&mut evaluator);
    } else {
        reset_terminal_host();
        reset_terminal_runtime();
    }
    // GNU Emacs does NOT disable GC during startup — GC runs normally.
    // The bc_buf refactor and conservative stack scanning ensure all
    // bytecode VM values are reachable during collection.
    evaluator.set_variable("dump-mode", Value::NIL);
    tracing::info!("Context initialized");

    // 3. Bootstrap the host-side initial frame/buffers.
    let frame_id = match daemon_gui_plan {
        neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame => {
            // As a daemon that hosts graphics from startup does, keep the
            // initial frame on a terminal of its own and leave the primary slot
            // unused for the connection. GNU `x_term_init` creates a new
            // terminal for a display, so the initial frame stays on
            // `initial_terminal`, with no window system, after the last
            // graphical frame is deleted. This runs before the outer command
            // loop starts, so no keyboard is reading from the slot it retires.
            let frame_id = bootstrap_gui_startup_terminal(&mut evaluator);
            neovm_core::emacs_core::terminal::pure::retire_unattached_initial_terminal(
                &mut evaluator,
            )
            .expect("daemon bootstrap reserved the graphical terminal without attached frames");
            frame_id
        }
        // `OpenAtStartup` reaches here only when startup host creation failed above.
        neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::OpenAtStartup
        | neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::HeadlessOnly => {
            let _bootstrap = bootstrap_buffers(&mut evaluator, width, height, bootstrap_display);
            evaluator
                .frame_manager()
                .selected_frame()
                .expect("No selected frame after bootstrap")
                .id
        }
    };
    configure_gnu_startup_state(&mut evaluator, frame_id, &startup);
    if tty_init::should_enable_live_tty_io(&startup) {
        termcap_input::seed_input_decode_map_from_terminal(&mut evaluator);
    }

    maybe_install_startup_phase_trace(&mut evaluator);

    // 4. Create communication channels before entering GNU's outer
    //    recursive-edit command loop. GNU evaluates `top-level` from that
    //    outer loop, not directly from `main`.
    let comms = ThreadComms::new();
    let (emacs_comms, render_comms) = comms.split();
    let primary_window_size: SharedPrimaryWindowSize =
        Arc::new(Mutex::new(PrimaryWindowSize { width, height }));
    let tty_force_full_redraw = Arc::new(AtomicBool::new(false));
    let primary_tty_screen = primary_tty::PrimaryTtyScreen::default();
    let tty_input_pause = tty_frontend::TtyInputPause::new();
    let secondary_ttys = secondary_tty::SecondaryTtyRegistry::default();
    if tty_init::should_enable_live_tty_io(&startup) {
        set_terminal_host(Box::new(
            tty_frontend::TtyTerminalHost::with_emergency_escape(
                emacs_comms.cmd_tx.clone(),
                tty_input_pause.clone(),
                tty_force_full_redraw.clone(),
            ),
        ));
        evaluator.set_display_host(Box::new(tty_frontend::TtyPopupDisplayHost::new(
            primary_tty_screen.clone(),
        )));
    }

    // Prepare the unbounded native publication owner before the reader can
    // acquire input. The Context retains it until activation at the original step.
    let mut late_gui_input: Option<neovm_core::host_input::HostInputPublisher> = None;
    let (frontend, input_connection) = if startup.noninteractive {
        tracing::info!("TTY batch mode — skipping terminal init");
        (FrontendHandle::Batch, TtyInputConnection::Noninteractive)
    } else {
        let input = neovm_core::host_input::HostInputPublisher::install(&mut evaluator);
        // A connection that opens later reuses this publisher. Installing
        // another would replace the connection the outer command loop reads,
        // and that loop returns the moment it is replaced.
        late_gui_input = Some(input.clone());
        let input_publisher = PrimaryInputPublisher::new(
            input.clone(),
            Arc::clone(&primary_window_size),
            evaluator.quit_requested.clone(),
        );
        let secondary_factory = secondary_tty::SecondaryTtyFactory::new(
            secondary_ttys.clone(),
            input,
            evaluator.quit_requested.clone(),
        );
        let frontend = if startup.daemon.is_some() {
            // Daemon input belongs only to deferred auxiliary terminals.
            drop(input_publisher);
            drop(emacs_comms.input_rx);
            tracing::info!("TTY daemon mode — skipping terminal init");
            FrontendHandle::Batch
        } else {
            if let Err(diagnostic) = tty_init::tty_check_terminal_powerful_enough() {
                eprintln!("{diagnostic}");
                std::process::exit(1);
            }
            if let Err(diagnostic) = tty_init::tty_init_terminal() {
                eprintln!("{diagnostic}");
                std::process::exit(1);
            }
            let reader_result = std::cfg_select! {
                unix => {{
                    // No bridge owns this unused bounded receiver. RenderComms
                    // still owns the original command and native resource lives.
                    drop(emacs_comms.input_rx);
                    tty_frontend::TtyInputReader::spawn_primary_with_pause(
                        render_comms,
                        input_publisher,
                        tty_input_pause,
                    )
                }}
                _ => {{
                    let reader = tty_frontend::TtyInputReader::spawn(render_comms);
                    if let Ok(reader) = &reader {
                        let capacity = reader.capacity_notifier();
                        let display_input_rx = emacs_comms.input_rx;
                        let mut input_publisher = input_publisher.into_legacy();
                        std::thread::Builder::new()
                            .name("input-bridge".to_string())
                            .spawn(move || {
                                while let Ok(event) = display_input_rx.recv() {
                                    if let Some(notifier) = &capacity
                                        && let Err(error) = notifier.notify_capacity()
                                    {
                                        tracing::error!(%error, "TTY bridge failed to signal input capacity");
                                    }
                                    match input_publisher.publish_display(&event) {
                                        Publication::Delivered => {}
                                        Publication::ReceiverClosed => break,
                                    }
                                }
                            })
                            .expect("Failed to spawn input bridge thread");
                    }
                    reader
                }}
            };
            let input_reader = match reader_result {
                Ok(reader) => reader,
                Err(error) => {
                    tty_init::tty_shutdown_terminal();
                    tracing::error!(%error, "Failed to start TTY input reader");
                    std::process::exit(1);
                }
            };
            tracing::info!("TTY frontend spawned (TtyRif single-thread redisplay)");
            FrontendHandle::TtyRifInput(input_reader)
        };
        (
            frontend,
            TtyInputConnection::Interactive { secondary_factory },
        )
    };

    // A Linux or macOS daemon starts unhosted, and when the display is hosted in
    // this same process, starts before the compositor exists. Give it the
    // establisher so the first graphical frame opens the connection, whether
    // the display was inherited or appeared after startup. Only an inherited
    // WAYLAND_SOCKET was opened at startup.
    let late_gui_connection = LateGuiConnectionHandle::default();
    if let (
        neomacs_display_runtime::display_identity::DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame,
        Some(input),
        Some(render_loop_host),
    ) = (daemon_gui_plan, late_gui_input, render_loop_host)
    {
        // The layer that installs the neo frame-creation method. The startup
        // GUI path loads it before any frame is asked for; a daemon has to load
        // it too, or `(make-frame '((window-system . neo)))` — which is what a
        // compositor calls — has no method to dispatch to and no connection is
        // ever opened. Nothing here needs a display: it provides `neomacs' and
        // loads two Lisp libraries.
        load_neomacs_gui_term_layer(&mut evaluator);
        evaluator.set_graphical_connection_establisher(Box::new(
            LateGraphicalConnectionEstablisher {
                startup: startup.clone(),
                interactivity,
                input,
                secondary_ttys: secondary_ttys.clone(),
                connection_handle: late_gui_connection.clone(),
                render_loop_host,
            },
        ));
    }

    // GNU --batch installs no primary keyboard receiver. Interactive daemon
    // sessions retain secondary input without creating primary TTY I/O.
    match input_connection {
        TtyInputConnection::Interactive { secondary_factory } => {
            // This is an interactively displayed session, so its frames show the
            // menu / tab / tool bars, which occupy rows of the window text area.
            // Mark each frame and recompute its window geometry so windows (and
            // their tab / header lines) render below the chrome.  Batch sessions
            // skip this block, leaving `displays_chrome` false so their
            // `window-edges` stay GNU-batch-compatible (root at line 0).
            for frame in evaluator
                .frame_manager_mut()
                .frames_mut()
                .filter(|_| startup.daemon.is_none())
            {
                frame.displays_chrome = true;
                frame.resize_pixelwise(frame.width, frame.height);
            }

            // Connect the evaluator at the original post-frontend step.
            evaluator.init_input_system();
            evaluator.set_tty_frame_host_factory(Box::new(secondary_factory));
            install_diagnostics_eval_hooks(&mut evaluator);
        }
        TtyInputConnection::Noninteractive => {
            evaluator.enable_batch_blocking_input();
            if neovm_core::face::realization::enabled() {
                // GNU allows an explicit make-terminal-frame even in --batch
                // (frame.c:1754-1823). Install the deferred auxiliary-device factory
                // without initializing a primary terminal or a keyboard receiver.
                let auxiliary_input_tx = neovm_core::host_input::HostInputPublisher::closed();
                let mut factory = secondary_tty::SecondaryTtyFactory::new(
                    secondary_ttys.clone(),
                    auxiliary_input_tx,
                    evaluator.quit_requested.clone(),
                );
                // A noninteractive daemon still installs redisplay immediately below.
                // Plain --batch waits until make-terminal-frame opens a device
                // (frame.c:1811) so elb-style batch never builds the display runtime.
                if startup.daemon.is_none() {
                    let render_registry = secondary_ttys.clone();
                    factory.defer_redisplay_until_open(Box::new(move |eval| {
                        frame_layout::install_headless_tty_redisplay(
                            eval,
                            Some(Box::new(move |eval| render_registry.render_selected(eval))),
                        );
                    }));
                }
                evaluator.set_tty_frame_host_factory(Box::new(factory));
            }
        }
    }

    // 8. Set up redisplay callback (layout engine + TTY RIF render).
    let daemon_tty_cleanup = secondary_ttys.clone();
    frame_layout::install_tty_redisplay_callback_with_screen(
        &mut evaluator,
        &startup,
        Some(tty_force_full_redraw),
        primary_tty_screen,
        Some(Box::new(move |eval| secondary_ttys.render_selected(eval))),
    );

    // Add undo boundary after startup so initial content isn't undoable
    evaluator
        .buffer_manager_view_mut()
        .append_undo_list_boundary_to_current();

    // 9. Enter GNU's outer command loop. This mirrors src/emacs.c, which
    //     enters recursive-edit and lets the outer command loop evaluate the
    //     `top-level` startup form before reading interactive input.
    // R2-C3: native-from-call-1 — mark the AOT preload members before first
    // dispatch, and before `after-pdump-load-hook` (see above).
    maybe_prepopulate_aot(mode, &evaluator);
    prepare_first_recursive_edit(&mut evaluator);
    tracing::info!("Entering GNU command loop (recursive-edit)...");
    mark_jit_command_loop_entry();
    let exit_status = neovm_core::emacs_core::keyboard::recursive_edit(&mut evaluator);
    if exit_status.is_ok() {
        tracing::info!("Command loop exited normally");
    } else {
        tracing::warn!("Command loop exited with error");
    }

    // 11. Shutdown
    tracing::info!("Shutting down...");
    let primary_reset_strings = neovm_core::emacs_core::terminal::pure::terminal_mode_strings_bytes(
        neovm_core::emacs_core::terminal::pure::TERMINAL_ID,
        "tty-mode-reset-strings",
    );
    daemon_tty_cleanup.close_all_with(|terminal_id| {
        neovm_core::emacs_core::terminal::pure::terminal_mode_strings_bytes(
            terminal_id,
            "tty-mode-reset-strings",
        )
    });
    // Drop any installed late GUI host (disconnecting InitialWindowOwner) and
    // cleanly stop/join the late render loop before process exit.
    evaluator.clear_display_host();
    let late_gui_exit = late_gui_connection.shutdown_and_join();
    let _ = emacs_comms.cmd_tx.try_send(
        neomacs_display_runtime::thread_comm::RenderCommand::Lifecycle(LifecycleCommand::Shutdown),
    );
    frontend.join();
    if tty_init::should_enable_live_tty_io(&startup) {
        tty_init::tty_shutdown_terminal_with(&primary_reset_strings);
    }
    log_clean_process_exit(process_started_at, &process_args);

    // The JIT's final report (same thread and placement rules as the
    // drain below). No-op unless a JIT report knob is set.
    maybe_report_jit_stats(&evaluator);

    // R2 increment C: persist this session's proven-hot JIT leaves before exit
    // (Context still alive on this eval thread; runs BEFORE the shutdown-request
    // early return so it fires on kill-emacs too). No-op unless NEOVM_AOT_PGO set.
    // Optional persistence invokes an unbounded external compiler. Daemon
    // shutdown must reach required TTY/process cleanup without waiting for it.
    if startup.daemon.is_none() {
        maybe_drain_aot_pgo(mode, &mut evaluator);
    }

    let mut exit_code = 0;
    let mut pending_restart = None;
    if let Some(request) = evaluator.shutdown_request() {
        if startup.daemon.is_some() {
            daemon_tty_cleanup.close_all();
        }
        if request.restart {
            let session = if startup.daemon.is_some() {
                process_restart::RestartSessionKind::Daemon
            } else {
                process_restart::RestartSessionKind::InteractiveTty
            };
            pending_restart = Some(PendingProcessRestart {
                plan: restart_plan,
                session,
            });
        }
        exit_code = request.exit_code;
    }

    leak_evaluator_for_process_exit(evaluator);
    TerminalSessionExit {
        exit_code,
        exit_disposition: late_gui_exit,
        restart: pending_restart,
    }
}

fn parse_write_doc_file_args(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Result<Option<PathBuf>, String> {
    let argv: Vec<OsString> = args.into_iter().map(Into::into).collect();
    // Exact build-tool invocation only: `neomacs --write-doc-file <PATH>` or
    // `neomacs --write-doc-file=<PATH>` so ordinary Emacs CLI flags (`--eval`,
    // `--`, etc.) can never accidentally trigger it.
    match argv.as_slice() {
        [_, flag, path] if flag == "--write-doc-file" => Ok(Some(PathBuf::from(path))),
        [_, flag] if flag == "--write-doc-file" => {
            Err("neomacs: option `--write-doc-file' requires an argument".to_string())
        }
        [_, arg] => match args::split_inline_value(arg) {
            (flag, Some(path)) if flag == "--write-doc-file" => {
                if path.is_empty() {
                    Err("neomacs: option `--write-doc-file' requires an argument".to_string())
                } else {
                    Ok(Some(PathBuf::from(path)))
                }
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

fn parse_batch_zygote_args(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Result<Option<(PathBuf, Option<PathBuf>)>, String> {
    let argv: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let mut socket: Option<PathBuf> = None;
    let mut dump_file: Option<PathBuf> = None;
    let mut missing_dump_file = false;
    let mut idx = 0usize;
    while idx + 1 < argv.len() {
        let arg = &argv[idx + 1];
        if arg == "--" {
            break;
        }
        if arg == "-x" {
            // Normal startup rewrites `-x` to `-scripteval`, which consumes
            // the next token as the script filename even though the sorter
            // table gives `-x` zero operands.
            idx = (idx + 2).min(argv.len().saturating_sub(1));
            continue;
        }
        if let (flag, Some(val)) = args::split_inline_value(arg)
            && flag == "--batch-zygote-socket"
        {
            socket = Some(PathBuf::from(val));
            idx += 1;
            continue;
        }
        if arg == "--batch-zygote-socket" {
            if let Some(val) = argv.get(idx + 2) {
                socket = Some(PathBuf::from(val));
                idx += 2;
                continue;
            }
            return Err("neomacs: option `--batch-zygote-socket' requires an argument".to_string());
        }
        // Reuse the normal startup parser's `-dump-file` / `--dump-file`
        // matching rules (GNU `emacs.c:942, 991`).
        match args::argmatch(&argv, &mut idx, "-dump-file", Some("--dump-file"), 6, true) {
            args::ArgMatch::Value(val) => {
                dump_file = Some(PathBuf::from(val));
                continue;
            }
            args::ArgMatch::MissingValue => {
                missing_dump_file = true;
                idx += 1;
                continue;
            }
            args::ArgMatch::NoMatch => {}
            args::ArgMatch::Bare => unreachable!(),
        }
        // Skip operands belonging to standard options (e.g. `--eval <form>`)
        // so an operand whose text begins with `--batch-zygote-socket=` is
        // never misinterpreted as a zygote launch flag.
        if let Some(matched) = args::classify_standard_arg(arg) {
            idx = (idx + 1 + matched.operands).min(argv.len().saturating_sub(1));
        } else {
            idx += 1;
        }
    }
    if let Some(sock) = socket {
        if missing_dump_file {
            return Err("neomacs: option `-dump-file' requires an argument".to_string());
        }
        Ok(Some((sock, dump_file)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod batch_zygote_arg_tests {
    use super::parse_batch_zygote_args;
    use std::path::PathBuf;

    #[test]
    fn parse_batch_zygote_args_ignores_standard_option_operands() {
        let args = [
            "neomacs",
            "--batch",
            "--eval",
            "--batch-zygote-socket=/tmp/should-not-match.sock",
        ]
        .into_iter()
        .map(String::from);
        assert_eq!(parse_batch_zygote_args(args), Ok(None));

        let args_after_dashdash = [
            "neomacs",
            "--batch",
            "--",
            "--batch-zygote-socket=/tmp/should-not-match.sock",
        ]
        .into_iter()
        .map(String::from);
        assert_eq!(parse_batch_zygote_args(args_after_dashdash), Ok(None));

        let script_x = ["neomacs", "-x", "--batch-zygote-socket=script.sock"]
            .into_iter()
            .map(String::from);
        assert_eq!(parse_batch_zygote_args(script_x), Ok(None));
    }

    #[test]
    fn parse_batch_zygote_args_accepts_separate_and_inline_forms() {
        let inline = [
            "neomacs",
            "--batch-zygote-socket=/tmp/z.sock",
            "--dump-file=/tmp/custom.pdump",
        ]
        .into_iter()
        .map(String::from);
        let expected = Ok(Some((
            PathBuf::from("/tmp/z.sock"),
            Some(PathBuf::from("/tmp/custom.pdump")),
        )));
        assert_eq!(parse_batch_zygote_args(inline), expected);

        let short_dump = [
            "neomacs",
            "--batch-zygote-socket",
            "/tmp/z.sock",
            "-dump-file",
            "/tmp/custom.pdump",
        ]
        .into_iter()
        .map(String::from);
        assert_eq!(parse_batch_zygote_args(short_dump), expected);

        let long_separate_dump = [
            "neomacs",
            "--batch-zygote-socket=/tmp/z.sock",
            "--dump-file",
            "/tmp/custom.pdump",
        ]
        .into_iter()
        .map(String::from);
        assert_eq!(parse_batch_zygote_args(long_separate_dump), expected);

        let separate = ["neomacs", "--batch-zygote-socket", "/tmp/z2.sock"]
            .into_iter()
            .map(String::from);
        assert_eq!(
            parse_batch_zygote_args(separate),
            Ok(Some((PathBuf::from("/tmp/z2.sock"), None)))
        );
    }

    #[test]
    fn parse_batch_zygote_args_rejects_missing_dump_file_or_socket_operand() {
        let missing_dump = [
            "neomacs",
            "--batch-zygote-socket=/tmp/z.sock",
            "--dump-file",
        ]
        .into_iter()
        .map(String::from);
        assert!(parse_batch_zygote_args(missing_dump).is_err());

        let missing_sock = ["neomacs", "--batch-zygote-socket"]
            .into_iter()
            .map(String::from);
        assert!(parse_batch_zygote_args(missing_sock).is_err());
    }
}

/// Bootstrap the fixed noninteractive TTY (`80x24`) initial frame and startup
/// buffers (`*scratch*`, ` *Minibuf-0*`, `*Messages*`). Env- and FD-independent,
/// so the batch fork-zygote can run it ONCE in the parent before `fork()`.
pub(crate) fn bootstrap_tty_batch_evaluator(evaluator: &mut Context) {
    let interactivity = Interactivity::from_noninteractive(true);
    let bootstrap_display = bootstrap_tty_display_config(interactivity);
    let (width, height) = startup_dimensions_for_tty(true, false);

    evaluator.setup_thread_locals();
    evaluator.enable_batch_blocking_input();
    reset_terminal_host();
    reset_terminal_runtime();
    // GNU Emacs does NOT disable GC during startup — GC runs normally.
    // The bc_buf refactor and conservative stack scanning ensure all
    // bytecode VM values are reachable during collection.
    evaluator.set_variable("dump-mode", Value::NIL);
    tracing::info!("Context initialized");

    // Bootstrap the host-side initial frame/buffers.
    let _bootstrap = bootstrap_buffers(evaluator, width, height, bootstrap_display);
}

/// Shared noninteractive `--batch` execution tail used by both normal batch
/// invocations and forked zygote children. Does not create interactive TTY
/// channels (`ThreadComms`) or spawn input reader threads.
fn run_tty_batch_evaluator(
    evaluator: Context,
    mode: RuntimeMode,
    startup: &StartupOptions,
    process_started_at: Instant,
    process_args: &[OsString],
    restart_plan: process_restart::ProcessRestartPlan,
) -> i32 {
    run_tty_batch_evaluator_inner(
        evaluator,
        mode,
        startup,
        process_started_at,
        process_args,
        restart_plan,
        false,
    )
}

/// Entry point for forked zygote children whose evaluator already ran
/// [`bootstrap_tty_batch_evaluator`] in the zygote parent before `fork()`.
pub(crate) fn run_tty_batch_evaluator_bootstrapped(
    evaluator: Context,
    mode: RuntimeMode,
    startup: &StartupOptions,
    process_started_at: Instant,
    process_args: &[OsString],
) -> i32 {
    let restart_plan = process_restart::ProcessRestartPlan::capture_for_args(process_args, None);
    run_tty_batch_evaluator_inner(
        evaluator,
        mode,
        startup,
        process_started_at,
        process_args,
        restart_plan,
        true,
    )
}

fn run_tty_batch_evaluator_inner(
    mut evaluator: Context,
    mode: RuntimeMode,
    startup: &StartupOptions,
    process_started_at: Instant,
    process_args: &[OsString],
    restart_plan: process_restart::ProcessRestartPlan,
    already_bootstrapped: bool,
) -> i32 {
    if !startup.noninteractive || startup.daemon.is_some() {
        eprintln!("neomacs: batch evaluator only supports noninteractive --batch sessions");
        return 1;
    }

    if already_bootstrapped {
        evaluator.setup_thread_locals();
        reset_terminal_host();
        reset_terminal_runtime();
        evaluator.set_variable("dump-mode", Value::NIL);
    } else {
        bootstrap_tty_batch_evaluator(&mut evaluator);
    }
    let frame_id = evaluator
        .frame_manager()
        .selected_frame()
        .expect("No selected frame after bootstrap")
        .id;
    configure_gnu_startup_state(&mut evaluator, frame_id, startup);
    evaluator.configure_restart_preflight(restart_plan.preflight());
    maybe_install_startup_phase_trace(&mut evaluator);

    tracing::info!("TTY batch mode — skipping terminal init");
    let secondary_ttys = secondary_tty::SecondaryTtyRegistry::default();
    if neovm_core::face::realization::enabled() {
        // GNU allows an explicit make-terminal-frame even in --batch
        // (frame.c:1754-1823). Install the deferred auxiliary-device factory
        // without initializing a primary terminal or a keyboard receiver.
        let auxiliary_input_tx = neovm_core::host_input::HostInputPublisher::closed();
        let mut factory = secondary_tty::SecondaryTtyFactory::new(
            secondary_ttys.clone(),
            auxiliary_input_tx,
            evaluator.quit_requested.clone(),
        );
        // Plain --batch waits until make-terminal-frame opens a device
        // (frame.c:1811) so elb-style batch never builds the display runtime.
        let render_registry = secondary_ttys.clone();
        factory.defer_redisplay_until_open(Box::new(move |eval| {
            frame_layout::install_headless_tty_redisplay(
                eval,
                Some(Box::new(move |eval| render_registry.render_selected(eval))),
            );
        }));
        evaluator.set_tty_frame_host_factory(Box::new(factory));
    }

    // 8. Set up redisplay callback (deferred headless TTY RIF render).
    let daemon_tty_cleanup = secondary_ttys.clone();
    frame_layout::install_tty_redisplay_callback_with_screen(
        &mut evaluator,
        startup,
        None,
        primary_tty::PrimaryTtyScreen::default(),
        Some(Box::new(move |eval| secondary_ttys.render_selected(eval))),
    );

    // Add undo boundary after startup so initial content isn't undoable
    evaluator
        .buffer_manager_view_mut()
        .append_undo_list_boundary_to_current();

    // 9. Enter GNU's outer command loop (`recursive-edit`).
    maybe_prepopulate_aot(mode, &evaluator);
    prepare_first_recursive_edit(&mut evaluator);
    tracing::info!("Entering GNU command loop (recursive-edit)...");
    mark_jit_command_loop_entry();
    let exit_status = neovm_core::emacs_core::keyboard::recursive_edit(&mut evaluator);
    if exit_status.is_ok() {
        tracing::info!("Command loop exited normally");
    } else {
        tracing::warn!("Command loop exited with error");
    }

    // 11. Shutdown
    tracing::info!("Shutting down...");
    daemon_tty_cleanup.close_all_with(|terminal_id| {
        neovm_core::emacs_core::terminal::pure::terminal_mode_strings_bytes(
            terminal_id,
            "tty-mode-reset-strings",
        )
    });
    log_clean_process_exit(process_started_at, process_args);
    maybe_report_jit_stats(&evaluator);
    maybe_drain_aot_pgo(mode, &mut evaluator);

    let mut exit_code = 0;
    if let Some(request) = evaluator.shutdown_request() {
        if request.restart {
            restart_plan.execute_or_log_failure(
                process_restart::RestartSessionKind::Batch,
                ProcessExitDisposition::Normal,
            );
        }
        exit_code = request.exit_code;
    }

    leak_evaluator_for_process_exit(evaluator);
    exit_code
}

fn leak_evaluator_for_process_exit(evaluator: Context) {
    // GNU Emacs does not walk the Lisp heap and free every object on normal
    // process exit; the OS reclaims the image.  Keep Rust from doing a deep
    // `Context` destructor pass after the command loop has already shut down.
    std::mem::forget(evaluator);
}

fn log_clean_process_exit(started_at: Instant, args: &[OsString]) {
    tracing::info!(
        duration_ms = %started_at.elapsed().as_millis(),
        command_args = ?args,
        "Neomacs exited cleanly"
    );
}

// ---------------------------------------------------------------------------
// Bootstrap dump mode
// ---------------------------------------------------------------------------

fn run_temacs_dump_mode(dump_mode: LoadupDumpMode, startup: &StartupOptions) {
    // Logging is already initialized by `run()` before this function is
    // called; calling `init()` again here is redundant (it would be a
    // no-op anyway because the global subscriber is set once).
    tracing::info!(
        "{} {} starting raw loadup dump (dump-mode={}, pid={})",
        RuntimeMode::Raw.binary_name(),
        neomacs_display_runtime::VERSION,
        dump_mode.as_gnu_string(),
        std::process::id()
    );

    let invocation = raw_dump_loadup_invocation(startup, dump_mode);
    let eval = neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_for_loadup(
        BOOTSTRAP_CORE_FEATURES,
        &invocation,
    )
    .expect("temacs bootstrap dump should succeed");

    if let Some(request) = eval.shutdown_request()
        && request.exit_code != 0
    {
        std::process::exit(request.exit_code);
    }
}

#[allow(dead_code)]
fn register_workspace_carrier_tls() {
    use neovm_core::emacs_core::eval::{CarrierTlsReset, register_carrier_tls_reset};
    std::cfg_select! {
        debug_assertions => {
            register_carrier_tls_reset(CarrierTlsReset::with_fingerprint(
                "neomacs-layout-engine",
                neomacs_layout_engine::reset_carrier_tls,
                neomacs_layout_engine::carrier_tls_fingerprint,
            ));
            register_carrier_tls_reset(CarrierTlsReset::with_fingerprint(
                "neomacs-terminfo",
                neomacs_terminfo::reset_carrier_tls,
                neomacs_terminfo::carrier_tls_fingerprint,
            ));
            // The display authority is World state, not carrier TLS: it holds
            // layout caches and the font metrics service, never a Lisp `Value`,
            // and is installed once per World. That is why no reset entry is
            // registered for it here.
        }
        _ => {
            register_carrier_tls_reset(CarrierTlsReset::new(
                "neomacs-layout-engine",
                neomacs_layout_engine::reset_carrier_tls,
            ));
            register_carrier_tls_reset(CarrierTlsReset::new(
                "neomacs-terminfo",
                neomacs_terminfo::reset_carrier_tls,
            ));
            // The display authority is World state (layout caches and font
            // metrics, never a Lisp `Value`); see the debug block above.
        }
    }
}

pub fn main() {
    #[cfg(windows)]
    windows_app_id::apply_neomacs_process_identity();
    // SAFETY: first statement at process entry before any runtime threads are
    // spawned (required by `std::env::set_var` in macOS bundle init).
    unsafe {
        neomacs_display_runtime::macos_bundle_runtime::configure_before_threads();
    }
    register_workspace_carrier_tls();
    platform_startup::install_gc_memory_allocator_sampler();

    // Before the evaluator can build an image, mark this as a shipped editor.
    // It must do what GNU does about bytecode older than its source -- name the
    // file and start anyway (`src/lread.c:1379`) -- rather than refuse, which is
    // what every OTHER process linking neovm-core now does by default.
    //
    // The default is inverted deliberately (ledger 206).  Ledger 202 asked
    // `cfg!(test)`, a fact about a compilation unit, so the refusal was live
    // for neovm-core's own 482 in-process tests and dark for the 62 in this
    // crate and the 13 in neomacs-layout-engine, which link neovm-core as an
    // ordinary dependency.  Asking the PROCESS instead means a test binary in
    // any crate is covered without opting in, and only the editor opts out.
    //
    // `bootstrap-neomacs` and `neomacs-temacs` are byte copies of this binary
    // and so run this line too -- they must, because `fresh-build` drives them
    // across a tree whose `.elc` are mid-recompile.
    neovm_core::emacs_core::load::announce_shipped_editor_process();
    // SAFETY: still single-threaded at process entry; no threads exist before
    // `run` performs its early env/fork initialization.
    unsafe {
        run(runtime_mode_from_argv(std::env::args_os()));
    }
}

// ---------------------------------------------------------------------------
// Bootstrap helpers
// ---------------------------------------------------------------------------

struct BootstrapResult {
    #[allow(dead_code)]
    scratch_id: BufferId,
    #[allow(dead_code)]
    minibuf_id: BufferId,
}

#[derive(Clone, Copy, Debug)]
struct BootstrapFrameMetrics {
    char_width: f32,
    char_height: f32,
    font_pixel_size: f32,
}

impl BootstrapFrameMetrics {
    const TTY: Self = Self {
        char_width: 1.0,
        char_height: 1.0,
        font_pixel_size: 16.0,
    };
}

fn font_otf_capability_for_file(
    file: &str,
    face_index: u32,
) -> Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>> {
    neomacs_layout_engine::font::probe::otf_capability(file, face_index).map(|caps| {
        std::sync::Arc::new(neomacs_layout_engine::font::probe::otf_capability_to_core(
            &caps,
        ))
    })
}

fn font_otf_capability_for_asset(
    asset: &neomacs_display_protocol::font::FontOutlineAsset,
) -> Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>> {
    match asset {
        neomacs_display_protocol::font::FontOutlineAsset::File(file) => {
            font_otf_capability_for_file(file.path(), file.face_index())
        }
        neomacs_display_protocol::font::FontOutlineAsset::Memory(memory) => {
            neomacs_layout_engine::font::probe::otf_capability_from_bytes(
                memory.bytes(),
                memory.face_index(),
            )
            .map(|caps| {
                std::sync::Arc::new(neomacs_layout_engine::font::probe::otf_capability_to_core(
                    &caps,
                ))
            })
        }
    }
}

fn core_font_px_metrics(
    metrics: neomacs_layout_engine::font::probe::FontPxMetrics,
) -> neovm_core::emacs_core::eval::FontPxProbeResult {
    neovm_core::emacs_core::eval::FontPxProbeResult {
        pixel_size: metrics.pixel_size,
        height: metrics.height,
        ascent: metrics.ascent,
        descent: metrics.descent,
        max_width: metrics.max_width,
        space_width: metrics.space_width,
        average_width: metrics.average_width,
    }
}

/// Cross the layout/core boundary for one exact host-selected font.
///
/// Keeping this projection in one place makes the Lisp font object, frame
/// geometry, glyph lookup, and OTF capability describe the same realization.
fn core_opened_font_from_selection(
    font: SelectedFontInfo,
    mut capability_for_file: impl FnMut(&str, u32) -> Option<std::sync::Arc<FontOtfCapability>>,
) -> ResolvedOpenedFont {
    let identity = &font.resolved.identity;
    let capability = identity
        .backend
        .has_otf_capability()
        .then(|| {
            identity
                .file_path
                .as_deref()
                .and_then(|file| capability_for_file(file, identity.file_face_index()))
        })
        .flatten();
    ResolvedOpenedFont {
        resolved: font.resolved,
        foundry: font.foundry.as_deref().map(LispString::from_utf8),
        slant: font.slant,
        metrics: core_font_px_metrics(font.metrics),
        capability,
    }
}

#[cfg(test)]
fn bootstrap_frame_metrics() -> BootstrapFrameMetrics {
    bootstrap_frame_metrics_for_font_sizing(FontSizing::native_gui())
}

#[cfg(test)]
fn bootstrap_frame_metrics_for_font_sizing(font_sizing: FontSizing) -> BootstrapFrameMetrics {
    let font_pixel_size = font_sizing.face_height_to_layout_pixels(100);
    let mut metrics_svc = FontMetricsService::new();
    let metrics = metrics_svc.font_metrics("Monospace", 400, false, font_pixel_size);
    BootstrapFrameMetrics {
        char_width: metrics.char_width.max(1.0),
        char_height: metrics.line_height.max(1.0),
        font_pixel_size,
    }
}

fn bootstrap_buffers(
    eval: &mut Context,
    width: u32,
    height: u32,
    display: BootstrapDisplayConfig,
) -> BootstrapResult {
    let font = startup_font::BootstrapFont::select(&display)
        .expect("bootstrap requires a usable font on graphical displays");
    bootstrap_buffers_with_font(eval, width, height, display, font)
}

fn bootstrap_buffers_with_font(
    eval: &mut Context,
    width: u32,
    height: u32,
    display: BootstrapDisplayConfig,
    font: startup_font::BootstrapFont,
) -> BootstrapResult {
    let frame_metrics = font.metrics();
    // Reuse GNU startup buffers instead of creating duplicate names on top of
    // cached bootstrap state.
    let scratch_id = eval
        .buffer_manager_view_mut()
        .get_or_create_buffer("*scratch*");
    let _ = eval
        .buffer_manager_view_mut()
        .clear_buffer_labeled_restrictions(scratch_id);
    // Don't insert scratch content here. GNU Emacs populates
    // *scratch* from startup.el:2948 via
    //   (insert (substitute-command-keys initial-scratch-message))
    // which handles \\[...] key-binding expansion and backtick →
    // curly-quote conversion via text-quoting-style. Hardcoding
    // the content in Rust bypassed both of those, producing bare
    // "C-x C-f" instead of quoted "'C-x C-f'".
    let _ = eval
        .buffer_manager_view_mut()
        .widen_and_goto_end(scratch_id);

    // Set *scratch* as the current buffer
    let _ = eval.select_current_buffer(
        scratch_id,
        neovm_core::emacs_core::eval::BufferRecording::Recorded,
    );

    // GNU `get_minibuffer (0)`: the pool's inactive minibuffer.
    let mini_id = eval
        .buffer_manager_view_mut()
        .inactive_minibuffer()
        .buffer();
    let _ = eval
        .buffer_manager_view_mut()
        .clear_buffer_labeled_restrictions(mini_id);
    let _ = eval
        .buffer_manager_view_mut()
        .configure_buffer_undo_list(mini_id, Value::NIL);
    let _ = eval.buffer_manager_view_mut().widen_buffer(mini_id);
    let _ = eval
        .buffer_manager_view_mut()
        .goto_buffer_emacs_byte_pos(mini_id, EmacsBytePos::new(0));

    let msg_id = eval
        .buffer_manager_view_mut()
        .get_or_create_buffer("*Messages*");
    let _ = eval
        .buffer_manager_view_mut()
        .clear_buffer_labeled_restrictions(msg_id);
    let _ = eval
        .buffer_manager_view_mut()
        .clear_buffer_text_and_reset_point(msg_id);
    let _ = eval
        .buffer_manager_view_mut()
        .note_buffer_order_tail(msg_id);

    let frame_id = {
        let frame_manager = eval.frame_manager();
        let selected = frame_manager.selected_frame().map(|frame| frame.id);
        let should_reuse_existing = selected.is_some() && frame_manager.frame_list().len() == 1;
        (selected, should_reuse_existing)
    };
    let frame_id = if frame_id.1 {
        let frame_id = frame_id.0.expect("selected startup frame");
        tracing::info!(
            "Reusing existing startup frame {:?} as bootstrap frame ({}x{})",
            frame_id,
            width,
            height
        );
        frame_id
    } else {
        let frame_id = eval
            .frame_manager_mut()
            .create_frame("F1", width, height, scratch_id);
        tracing::info!(
            "Created frame {:?} ({}x{}) with *scratch*={:?}",
            frame_id,
            width,
            height,
            scratch_id
        );
        frame_id
    };
    let _ = eval.frame_manager_mut().select_frame(frame_id);

    // GNU's startup selects `*scratch*' in the initial window and
    // `record_buffer' (src/buffer.c) puts it at the front of the frame's
    // `buffer_list', so `(frame-parameter nil 'buffer-list)' returns
    // `("*scratch*")' immediately after startup.  The frame's `buffer_list' is
    // not serialized in the pdump, so seed it here -- the runtime point where
    // the initial frame is established showing `*scratch*' -- mirroring GNU's
    // early `record_buffer'.  No `buffer-list-update-hook' runs (it predates
    // any user hook registration, as in GNU).
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        if !frame.buffer_list.contains(&scratch_id) {
            frame.buffer_list.retain(|bid| *bid != scratch_id);
            frame.buffer_list.insert(0, scratch_id);
        }
        frame.buried_buffer_list.retain(|bid| *bid != scratch_id);
    }

    // Seed frame parameters so GNU Lisp startup sees the correct host surface.
    //
    // Use the authoritative `startup.noninteractive` flag, NOT the obarray
    // `noninteractive` value: the latter is only seeded later (see below, where
    // we `set_variable("noninteractive", ...)`), so at this point it still
    // holds the stale value baked into the batch-built pdump (t). Reading it
    // here marked the interactive TTY frame as the initial frame, which made
    // `frame-initial-p' return t and `debug' (debug.el) take its
    // non-interactive `message'-only branch instead of displaying *Backtrace*.
    let initial_tty_frame =
        display.frontend() == FrontendKind::Tty && display.interactivity.is_batch();
    // Preserve the host-selected bootstrap font across GNU face
    // finalization.  That Lisp pass may update live frame font state while it
    // computes specifications, but the opening host frame's font and geometry
    // remain the startup policy inputs until normal user configuration runs.
    let (bootstrap_font, bootstrap_font_name) = match font {
        // A terminal frame has no `FRAME_FONT`.
        startup_font::BootstrapFont::Tty => (None, Value::string("fixed")),
        startup_font::BootstrapFont::Gui(font) => {
            let selected = (*font).into_selected();
            let mut face = neovm_core::face::Face::new("default");
            face.height = Some(FaceHeight::Absolute(
                display
                    .font_sizing()
                    .face_height_tenths_for_layout_pixels(selected.metrics.pixel_size.max(1)),
            ));
            let matched = ResolvedFontMatch {
                glyph_code: None,
                font: core_opened_font_from_selection(selected, font_otf_capability_for_file),
            };
            let opened =
                neovm_core::emacs_core::font::opened_font_from_resolved_match(&face, &matched);
            let name = neovm_core::emacs_core::font::public_frame_font_parameter_value(opened);
            (Some(opened), name)
        }
    };
    let bootstrap_font_snapshot = bootstrap_font.map(|font| {
        font.as_vector_data()
            .map(|items| Value::vector(items.to_vec()))
            .unwrap_or(font)
    });
    let bootstrap_root_scope = neovm_core::emacs_core::eval::save_scratch_gc_roots();
    if let Some(snapshot) = bootstrap_font_snapshot {
        neovm_core::emacs_core::eval::push_scratch_gc_root(snapshot);
    }
    neovm_core::emacs_core::eval::push_scratch_gc_root(bootstrap_font_name);
    if display.frontend() == FrontendKind::Tty {
        // GNU `make_initial_frame` resets its dedicated `tty_frame_count` and
        // assigns F1.  The reused pdump surrogate's internal FrameId is not a
        // presentation ordinal.
        let assigned = eval
            .frame_manager_mut()
            .assign_initial_tty_frame_name(frame_id);
        debug_assert!(assigned, "selected startup frame must remain live");
    }
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        // Font parameter resolution creates a FontMetricsService which
        // scans the system font database (~500ms). Skip for TTY where
        // font parameters are unused — TTY uses 1x1 character cells.
        // Reused startup frames must be normalized back to GNU's initial-frame
        // surface: generated name (e.g. "F1"), nil title, nil icon-name.
        if display.frontend() != FrontendKind::Tty {
            // This is likewise the one initial GUI frame, whose existing
            // bootstrap contract is F1. Terminal F<n> allocation is owned by
            // FrameManager's GNU-shaped tty_frame_count analogue above.
            frame.set_generated_name_value(Value::string("F1"));
        }
        frame.clear_title();
        frame.icon_name = Value::NIL;
        frame.initial = initial_tty_frame;
        frame.width = width;
        frame.height = height;
        frame.visibility = FrameVisibility::Visible;
        if let Some(window_system) = display.window_system_symbol() {
            frame.set_window_system(Some(Value::symbol(window_system)));
            frame.install_gnu_gui_default_parameters();
        } else {
            frame.set_window_system(None);
        }
        if let BootstrapDisplayKind::Gui { identity, .. } = &display.kind {
            frame.set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));
            frame.set_parameter(
                Value::symbol("display-type"),
                Value::symbol(display.display_type_symbol()),
            );
            frame.set_parameter(
                Value::symbol("background-mode"),
                Value::symbol(display.background_mode),
            );
        } else {
            frame.set_display_identity(FrameDisplayIdentity::default());
            frame.remove_parameter(Value::symbol("display-type"));
            frame.remove_parameter(Value::symbol("background-mode"));
        }
        frame.set_known_parameter(FrameParam::Font, bootstrap_font_name);
        // `FRAME_FONT`: no user requested this font, so `font-parameter`
        // stays unset (src/frame.c:5241-5245).
        frame.frame_font = bootstrap_font;
        // GNU frame.c: initial frame title is NULL (unset). The %F
        // mode-line construct falls through to frame->name ("F1") when
        // title is unset. Don't set a title here — let %F show the
        // frame name, matching GNU behaviour.

        frame.font_pixel_size = frame_metrics.font_pixel_size;
        if display.frontend() == FrontendKind::Tty {
            // TTY frames use 1x1 character cell metrics
            // (GNU Emacs frame.c:1184-1185: column_width=1, line_height=1).
            frame.char_width = 1.0;
            frame.char_height = 1.0;
            // The minibuffer was created with a pixel height (16.0) in Frame::new.
            // For TTY, resize it to 1 row (char_height=1.0) before sync.
            if let Some(mini) = frame.minibuffer_leaf.as_mut() {
                let b = *mini.bounds();
                mini.set_bounds(neovm_core::window::Rect::new(b.x, b.y, b.width, 1.0));
            }
        } else {
            frame.char_width = frame_metrics.char_width;
            frame.char_height = frame_metrics.char_height;
        }
        frame.sync_tab_bar_height_from_parameters();
        // Match GNU `frame.c:1307-1309` (TTY frame init):
        //   FRAME_MENU_BAR_LINES (f) = NILP (Vmenu_bar_mode) ? 0 : 1;
        // On TTY frames neomacs has no per-frame default-frame-alist
        // bridge yet, so seed the parameter directly here when the
        // frontend is TTY before calling `sync_menu_bar_height_from_parameters`.
        // The GUI path has its own menu bar pipeline (see
        // `neomacs-display-runtime`) and never goes through this code,
        // so we only need to set the parameter for `FrontendKind::Tty`.
        if display.frontend() == FrontendKind::Tty {
            frame.set_initial_default_parameter(
                FrameParam::MenuBarLines.symbol(),
                neovm_core::emacs_core::Value::fixnum(1),
            );
        }
        frame.sync_menu_bar_height_from_parameters();
        frame.sync_tool_bar_height_from_parameters();
        frame.root_window_mut().reset_mode_line_base();
        if let Window::Leaf {
            buffer_id,
            window_start,
            point,
            ..
        } = frame.root_window_mut()
        {
            *buffer_id = scratch_id;
            *window_start = LispCharPos1::ONE;
            *point = LispCharPos1::ONE;
        }
    }
    eval.create_window_markers_for_root(frame_id, scratch_id);
    if display.frontend() == FrontendKind::Gui {
        initialize_reused_gui_startup_frame(eval, frame_id);
    } else {
        eval.set_face_attribute(
            "default",
            LFaceAttr::Foreground,
            neovm_core::face::FaceAttrValue::Unspecified,
        );
        eval.set_face_attribute(
            "default",
            LFaceAttr::Background,
            neovm_core::face::FaceAttrValue::Unspecified,
        );
    }

    if display.window_system_symbol().is_some() {
        if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            frame.set_known_parameter(FrameParam::Font, bootstrap_font_name);
            frame.frame_font = bootstrap_font_snapshot;
            frame.font_pixel_size = frame_metrics.font_pixel_size;
            frame.char_width = frame_metrics.char_width;
            frame.char_height = frame_metrics.char_height;
        }
        neovm_core::emacs_core::font::seed_live_frame_default_face_from_frame_font(eval, frame_id);
        // GNU registers the port's font drivers and applies `font-backend`
        // when it creates the initial window-system frame.
        if let BootstrapDisplayKind::Gui { identity, .. } = &display.kind
            && let Some(port) = neovm_core::emacs_core::font::font_driver_port(identity.backend())
        {
            // nil asks for the defaults, and every port registers a driver
            // nothing supersedes, so GNU's "No font backend available"
            // cannot arise here.
            match neovm_core::emacs_core::font::FontBackendPlan::prepare(
                eval,
                port,
                neovm_core::emacs_core::Value::NIL,
            ) {
                Ok(plan) => {
                    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                        plan.commit(frame);
                    }
                }
                Err(error) => tracing::error!(?error, "initial frame font-backend"),
            }
        }
        // Bootstrap callers inspect the default face and establish initial
        // geometry before the normal redisplay callback exists.  Materialize
        // the newly seeded specification once for those consumers.
        eval.sync_runtime_faces_for_frame(frame_id);
    }
    neovm_core::emacs_core::eval::restore_scratch_gc_roots(bootstrap_root_scope);

    // Fix window geometry: root window takes frame height minus minibuffer.
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        let mini_h = frame.char_height.max(1.0);
        let mini_y = height as f32 - mini_h;
        if let Window::Leaf { bounds, .. } = frame.root_window_mut() {
            bounds.height = mini_y;
        }
        if let Some(mini_leaf) = &mut frame.minibuffer_leaf {
            mini_leaf.reset_mode_line_base();
        }
        if let Some(mini_leaf) = &mut frame.minibuffer_leaf
            && let Window::Leaf {
                buffer_id,
                window_start,
                point,
                bounds,
                ..
            } = mini_leaf
        {
            *buffer_id = mini_id;
            *window_start = LispCharPos1::ONE;
            *point = LispCharPos1::ONE;
            bounds.y = mini_y;
            bounds.height = mini_h;
            bounds.width = width as f32;
        }
    }
    eval.create_window_markers_for_minibuffer(frame_id, mini_id);
    if display.frontend() == FrontendKind::Gui {
        // Startup has now finalized the font and root/minibuffer geometry.
        neovm_core::emacs_core::window_cmds::adjust_frame_glyph_matrices(eval, frame_id);
    }

    BootstrapResult {
        scratch_id,
        minibuf_id: mini_id,
    }
}

/// GNU `init_cmdargs` (src/emacs.c:509-519): `invocation-name' is the
/// non-directory part of argv[0] AS INVOKED — never the canonicalized
/// binary.  A symlinked invocation (a relocated cargo target, a versioned
/// bin dir) reports the symlink's name, which is what child-process
/// diagnostics built on `initial_argv0' print and what normalizers built
/// on `invocation-*' must match.
fn invocation_name() -> OsString {
    invocation_name_from_argv0(None)
}

fn invocation_name_from_argv0(argv0: Option<&OsStr>) -> OsString {
    let raw = argv0
        .map(PathBuf::from)
        .or_else(|| std::env::args_os().next().map(PathBuf::from));
    raw.and_then(|raw| raw.file_name().map(OsStr::to_os_string))
        .unwrap_or_else(|| OsString::from("neomacs"))
}

/// GNU `init_cmdargs` (src/emacs.c:518-549): `invocation-directory' is the
/// directory part of argv[0] as invoked; a bare argv[0] (no directory)
/// falls back to a PATH search; a relative directory is made absolute
/// against the directory the editor was launched from, before `--chdir`.
/// Never canonicalized: the as-invoked path is the observable contract.
fn invocation_directory_from_argv0(
    argv0: Option<&OsStr>,
    launch_directory: Option<&Path>,
) -> PathBuf {
    let raw = argv0
        .map(PathBuf::from)
        .or_else(|| std::env::args_os().next().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("neomacs"));
    let directory = match raw.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            if raw.is_absolute() {
                Some(parent.to_path_buf())
            } else {
                launch_directory.map(|base| platform_startup::expand_relative_path(base, parent))
            }
        }
        // No directory component: search the PATH for the invoked name,
        // mirroring GNU's `openp' fallback (src/emacs.c:521-549). Relative and
        // empty PATH entries are expanded against the launch directory so
        // `invocation-directory` is always absolute and survives `--chdir`;
        // when no launch directory pathname is available, skip relative/empty
        // entries rather than falsely probing against `/`.
        _ => {
            let name = raw.file_name().unwrap_or_else(|| OsStr::new("neomacs"));
            let path_var = std::env::var_os("PATH").unwrap_or_default();
            resolve_invocation_dir_from_path(name, &path_var, launch_directory)
        }
    };
    directory.unwrap_or_else(|| PathBuf::from("/"))
}

fn resolve_invocation_dir_from_path(
    name: impl AsRef<Path>,
    path_var: &OsStr,
    launch_directory: Option<&Path>,
) -> Option<PathBuf> {
    std::env::split_paths(path_var).find_map(|dir| {
        let candidate_dir = if dir.as_os_str().is_empty() {
            launch_directory?.to_path_buf()
        } else if dir.is_absolute() {
            dir
        } else {
            // Preserve `..` components so symlink traversal (e.g.
            // `PATH=link/../bin`) matches the kernel's `execvp` lookup.
            launch_directory?.join(&dir)
        };
        candidate_dir.join(&name).is_file().then_some(candidate_dir)
    })
}

/// GNU starts even a graphical session with only its initial terminal frame.
/// Keep its terminal owner distinct from the graphical connection used later
/// by x-create-frame; no native window or graphical Lisp frame is needed here.
fn bootstrap_gui_startup_terminal(eval: &mut Context) -> FrameId {
    const INITIAL_TERMINAL: u64 = 1;
    ensure_terminal_runtime_owner(
        INITIAL_TERMINAL,
        "initial_terminal",
        TerminalRuntimeConfig::inactive(),
    );
    let frame_id = if let Some(frame) = eval.frame_manager().selected_frame() {
        frame.id
    } else {
        // GNU `init_buffer_once` / `init_buffer` (`src/buffer.c:4928,4939`)
        // always look up or create `*scratch*` via `Fget_buffer_create`, so a
        // pdump-restored `*scratch*` is reused rather than duplicated.
        let buffer = eval
            .buffer_manager_view_mut()
            .get_or_create_buffer("*scratch*");
        eval.frame_manager_mut()
            .create_frame_on_terminal("F1", INITIAL_TERMINAL, 80, 25, buffer)
    };
    eval.frame_manager_mut()
        .move_frame_to_terminal(frame_id, INITIAL_TERMINAL);
    bootstrap_buffers_with_font(
        eval,
        80,
        25,
        bootstrap_tty_display_config(Interactivity::Batch),
        startup_font::BootstrapFont::Tty,
    );
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("initial terminal frame");
    frame.initial = true;
    frame.displays_chrome = false;
    frame.set_known_parameter(FrameParam::ForegroundColor, Value::string("unspecified-fg"));
    frame.set_known_parameter(FrameParam::BackgroundColor, Value::string("unspecified-bg"));
    eval.sync_keyboard_terminal_owner();
    frame_id
}

fn configure_gnu_startup_state(eval: &mut Context, frame_id: FrameId, startup: &StartupOptions) {
    // Doom and similar configs deliberately raise `gc-cons-threshold` during
    // startup. Keep the measured arena-fragmentation ceiling active through
    // GNU's complete `normal-top-level`; startup.el clears this private flag
    // after the final startup/window hooks and a bounded settling window.
    //
    // INTERACTIVE SESSIONS ONLY. In a noninteractive (`--batch`) session the
    // user's whole script runs INSIDE `normal-top-level` (`command-line`
    // processes `-l`/`--eval`) and the settling timer never fires (no command
    // loop), so the 4 MB ceiling silently overrode `gc-cons-threshold` for the
    // entire run — 45 collections per 64 MB of consing at ANY setting, where
    // GNU (which has no ceiling) runs none; byte-compile drivers and every
    // batch benchmark paid it. GNU semantics rule in batch: the user's
    // threshold is the threshold.
    eval.set_variable(
        "neomacs--startup-gc-ceiling-active",
        if startup.noninteractive {
            Value::NIL
        } else {
            Value::T
        },
    );
    let argv = startup
        .forwarded_args
        .iter()
        .map(|argument| command_line_argument_value(argument))
        .collect::<Vec<_>>();
    let argv_left = argv.iter().skip(1).copied().collect::<Vec<_>>();
    let argv0 = startup.forwarded_args.first().map(OsString::as_os_str);
    let invocation_name = invocation_name_from_argv0(argv0);
    let invocation_directory = ForeignBytes::from_host_path(&invocation_directory_from_argv0(
        argv0,
        startup.launch_directory.as_deref(),
    ))
    .as_directory();

    eval.set_variable("command-line-args", Value::list(argv));
    eval.set_variable("command-line-args-left", Value::list(argv_left));
    eval.set_variable("command-line-processed", Value::NIL);
    eval.set_variable(
        "noninteractive",
        if startup.noninteractive {
            Value::T
        } else {
            Value::NIL
        },
    );
    // GNU `main' reads the locale from the environment and snapshots
    // `using_utf8 ()` into `text_quoting_flag` before any Lisp runs
    // (src/emacs.c:1653-1656); Lisp reads that bool as
    // `internal--text-quoting-flag` (src/doc.c:735-736).  A pdump carries the
    // value that built it, but GNU's C bool cannot be dumped, so every process
    // must restate it from its own locale -- and it must happen before
    // `normal-top-level`, where `startup--setup-quote-display` and
    // `(setq internal--text-quoting-flag t)` run interactively
    // (lisp/startup.el:1619-1620).
    eval.set_variable(
        "internal--text-quoting-flag",
        Value::bool_val(neovm_core::emacs_core::coding::process_locale_uses_utf8()),
    );
    if startup.noninteractive {
        // GNU emacs.c raises `gc-cons-percentage` and clears `undo-outer-limit`
        // for batch jobs (`src/emacs.c:1700-1707`).
        eval.set_variable("gc-cons-percentage", Value::make_float(1.0));
        eval.set_variable("undo-outer-limit", Value::NIL);
    } else {
        // GNU `syms_of_undo' (src/undo.c:459-474) gives `undo-outer-limit' a
        // 24MB default for interactive sessions.
        eval.set_variable("undo-outer-limit", Value::fixnum(24_000_000));
    }
    // Mirror GNU's C-side `no_site_lisp` / `build_details` globals as
    // Lisp variables. GNU itself does not expose them as Lisp vars (the
    // load-path / version code reads the C globals directly), but
    // surfacing them here lets oracle tests verify the parsed value.
    // The load-path derivation reads the same decision through
    // `load::set_no_site_lisp`, which `run` records before the runtime
    // image is activated. Defaults match GNU: no_site_lisp=false
    // means site-lisp is included; build-details=t means build-time
    // strings are populated.
    eval.set_variable(
        "no-site-lisp",
        if startup.no_site_lisp {
            Value::T
        } else {
            Value::NIL
        },
    );
    BuildDetails::from_omit_flag(startup.no_build_details).apply(eval);
    let (terminal_frame, frame_initial_frame, default_minibuffer_frame) = match startup.frontend {
        FrontendKind::Gui => {
            let already_graphical = eval
                .frame_manager()
                .get(frame_id)
                .is_some_and(|frame| frame.effective_window_system().is_some());
            if !already_graphical {
                eval.set_variable("window-system", Value::NIL);
                eval.set_variable(
                    "initial-window-system",
                    Value::symbol(gui_window_system_symbol()),
                );
                eval.set_variable("frame-initial-frame-alist", Value::NIL);
                (Value::make_frame(frame_id.0), Value::NIL, Value::NIL)
            } else {
                let terminal_frame_id = ensure_gnu_startup_terminal_frame(eval, frame_id);
                let window_system = Value::symbol(gui_window_system_symbol());
                eval.set_variable("window-system", window_system);
                eval.set_variable("initial-window-system", window_system);
                eval.set_variable(
                    "frame-initial-frame-alist",
                    opening_frame_initial_alist(eval, window_system),
                );
                (
                    Value::make_frame(terminal_frame_id.0),
                    Value::make_frame(frame_id.0),
                    Value::make_frame(frame_id.0),
                )
            }
        }
        FrontendKind::Tty => {
            eval.set_variable("window-system", Value::NIL);
            eval.set_variable("initial-window-system", Value::NIL);
            if tty_init::should_enable_live_tty_io(startup) {
                seed_live_tty_frame_parameters(eval, frame_id, startup);
            }
            (Value::make_frame(frame_id.0), Value::NIL, Value::NIL)
        }
    };
    eval.set_variable(
        "invocation-name",
        ForeignBytes::from_os_str(&invocation_name).into_unibyte_value(),
    );
    eval.set_variable(
        "invocation-directory",
        invocation_directory.into_unibyte_value(),
    );
    let cwd = std::env::current_dir().map_or_else(
        |_| ForeignBytes::from("/"),
        |directory| ForeignBytes::from_host_path(&directory).as_directory(),
    );
    eval.set_variable("default-directory", cwd.into_unibyte_value());
    if let Err(error) =
        eval.eval_str("(setq default-directory (abbreviate-file-name default-directory))")
    {
        tracing::warn!(?error, "failed to abbreviate startup default-directory");
    }
    if let Err(error) = eval.eval_str("(set-window-buffer (selected-window) (current-buffer))") {
        tracing::warn!(?error, "failed to record initially displayed buffer");
    }
    eval.set_variable("terminal-frame", terminal_frame);
    if startup.daemon.is_some()
        && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
    {
        frame.initial = true;
        // GNU's initial daemon frame is logically visible even though
        // its initial terminal has no real display. This also allows
        // deleting the last attached client frame without FORCE.
        frame.visibility = FrameVisibility::Visible;
        frame.displays_chrome = false;
    }
    eval.set_variable("frame-initial-frame", frame_initial_frame);
    // GNU `x-create-frame` names a frame with its own minibuffer its own
    // keyboard's `default-minibuffer-frame` (`src/xfns.c:5557-5564`), which
    // need not be the selected frame's keyboard here.
    if let Some(kb) = default_minibuffer_frame
        .as_frame_id()
        .and_then(|frame| eval.frame_kboard(FrameId(frame)))
    {
        eval.kset(
            kb,
            neovm_core::emacs_core::forward::KeyboardVariable::DefaultMinibufferFrame,
            default_minibuffer_frame,
        );
    }
    // COMPUTE the initial frame's display-derived parameters, and realize its
    // faces from their `defface` specs -- GNU's two calls, in GNU's order.
    //
    // `tty-set-up-initial-frame-faces` (lisp/faces.el:2409-2416) is
    //     (frame-set-background-mode frame t) (face-set-after-frame-default frame)
    // and C reaches it from `init_faces_initial` (src/dispnew.c:7178), called
    // by `init_display` (src/dispnew.c:7413-7422) after the pdump is loaded.
    // `x-create-frame-with-faces` (lisp/faces.el:2242-2243) makes the SAME two
    // calls for a window-system frame, so one pair serves both frontends here.
    //
    // `frame-set-background-mode` (lisp/frame.el:1526) is what DERIVES
    // `background-mode' and `display-type'; nothing in Rust may seed them,
    // because GNU's `make_initial_frame' (src/frame.c:1423) does not and our
    // `faces.el' load must not be able to see them (DIVERGENCES.md 157).
    //
    // This must run here — after `bootstrap_buffers` has finalized the frame —
    // because a realization done earlier does not survive the frame
    // re-bootstrap. Without it the frame-local face vectors are never populated
    // from the specs, so stock faces fall through to their bootstrap `Color`
    // defaults: `(face-attribute 'elisp-condition :foreground (selected-frame))`
    // returned the realized hex "#ff0000" instead of GNU's literal spec value
    // "red", `tab-bar` background "grey50" instead of "grey", and `:foreground
    // reset` faces reported `unspecified`. `face-set-after-frame-default` stores
    // each spec value verbatim (color parsing happens only at display time),
    // matching GNU's lface storage.
    if let Err(error) = eval.eval_str(
        "(progn
           (when (fboundp 'frame-set-background-mode)
             (frame-set-background-mode (selected-frame) t))
           (when (fboundp 'face-set-after-frame-default)
             (face-set-after-frame-default (selected-frame))))",
    ) {
        tracing::warn!(
            ?error,
            "failed to realize initial-frame faces from defface specs"
        );
    }
    // GNU init_frame_faces realizes the basic display faces before an
    // interactive frame reaches its first iterator (xfaces.c:671-688).
    eval.initialize_display_faces_for_frame(frame_id);
    // Skip the splash screen — its fill-region is extremely slow through
    // with_mirrored_evaluator.  Users who want it can set this to nil in
    // their init file.
    eval.set_variable("inhibit-startup-screen", Value::T);
}

fn seed_live_tty_frame_parameters(eval: &mut Context, frame_id: FrameId, startup: &StartupOptions) {
    let tty_name = tty_init::detect_tty_name(startup);
    let tty_type = tty_init::detect_tty_type();
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.set_parameter(Value::symbol("tty"), Value::string(tty_name));
        if let Some(tty_type) = tty_type {
            frame.set_parameter(Value::symbol("tty-type"), Value::string(tty_type));
        } else {
            frame.remove_parameter(Value::symbol("tty-type"));
        }
    }
    // NEITHER `background-mode' slot is written here.
    //
    // The FRAME parameter is DERIVED, by `frame-set-background-mode'
    // (lisp/frame.el:1526); seeding it directly is DIVERGENCES.md 157's bug.
    // Entry 157 moved the detected value onto GNU's own channel instead -- the
    // TERMINAL parameter that `frame-terminal-default-bg-mode'
    // (lisp/frame.el:1588-1599) reads -- and recorded that the HEURISTIC still
    // diverged, for a later entry.  DIVERGENCES.md 174 is that entry, and the
    // answer is that the value must not be invented at all.
    //
    // `frame-terminal-default-bg-mode' is the FIRST clause of the `cond' in
    // `frame--current-background-mode' (lisp/frame.el:1505-1524), so a non-nil
    // terminal parameter WINS over the background colour and the tty type --
    // and it wins permanently, which is why a light theme could never move the
    // mode.  GNU's only writer of that slot is `xterm--set-background-mode'
    // (lisp/term/xterm.el:1309-1316), from a real OSC-11 reply; `COLORFGBG'
    // appears nowhere in GNU.  With no reply the slot stays nil and GNU derives
    // the mode from the colour, defaulting to `light' for a tty type matching
    // "^\(xterm\|rxvt\|dtterm\|eterm\)" and `dark' otherwise.
    //
    // `display-type' needs no input at all: `frame-set-background-mode'
    // computes it as `color' iff `(tty-display-color-p frame)', which is t for
    // a live colour terminal.
}

fn ensure_gnu_startup_terminal_frame(eval: &mut Context, opening_frame_id: FrameId) -> FrameId {
    const GUI_STARTUP_TERMINAL_ID: u64 = 1;

    if let Some(existing) = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .find(|candidate| {
            *candidate != opening_frame_id
                && eval.frame_manager().get(*candidate).is_some_and(|frame| {
                    frame.visibility.is_invisible() && frame.effective_window_system().is_none()
                })
        })
    {
        return existing;
    }

    let seed_buffer_id = if let Some(id) = eval.buffer_manager().current_buffer_id() {
        id
    } else {
        eval.buffer_manager_view_mut()
            .get_or_create_buffer("*scratch*")
    };
    let (width, height, environment) = eval
        .frame_manager()
        .get(opening_frame_id)
        .map(|frame| {
            (
                frame.width.max(1),
                frame.height.max(1),
                frame.parameter("environment"),
            )
        })
        .unwrap_or((80, 25, None));
    ensure_terminal_runtime_owner(
        GUI_STARTUP_TERMINAL_ID,
        "startup_terminal",
        TerminalRuntimeConfig::inactive(),
    );
    let terminal_frame_id = eval.frame_manager_mut().create_frame_on_terminal(
        "Fstartup-tty",
        GUI_STARTUP_TERMINAL_ID,
        width,
        height,
        seed_buffer_id,
    );
    if let Some(frame) = eval.frame_manager_mut().get_mut(terminal_frame_id) {
        frame.visibility = FrameVisibility::Invisible;
        frame.set_window_system(None);
        // Keep display-type and background-mode so defface spec
        // conditions like (class color) (background dark) match
        // during early face resolution — critical for font-lock
        // and org-mode face colours.
        frame.set_parameter(Value::symbol("display-type"), Value::symbol("color"));
        frame.set_parameter(
            Value::symbol("background-mode"),
            Value::symbol(tty_init::detect_tty_background_mode()),
        );
        if let Some(environment) = environment {
            frame.set_parameter(Value::symbol("environment"), environment);
        }
    }
    terminal_frame_id
}

fn opening_frame_initial_alist(eval: &Context, window_system: Value) -> Value {
    let mut params = vec![Value::cons(Value::symbol("window-system"), window_system)];
    for symbol_name in ["initial-frame-alist", "default-frame-alist"] {
        if let Some(value) = eval.builtin_var_value_by_name(symbol_name)
            && let Some(items) = neovm_core::emacs_core::value::list_to_vec(&value)
        {
            params.extend(items);
        }
    }
    Value::list(params)
}

#[cfg(test)]
fn run_gnu_startup(eval: &mut Context) {
    increase_stack_limit();
    stacker::grow(64 * 1024 * 1024, || run_gnu_startup_inner(eval));
}

#[cfg(test)]
fn run_gnu_startup_inner(eval: &mut Context) {
    eval.setup_thread_locals();
    maybe_install_startup_phase_trace(eval);
    eval.eval_str(
        r#"
        (progn
          (defun neomacs--test-exit-startup-recursive-edit ()
            (remove-hook 'window-setup-hook
                         #'neomacs--test-exit-startup-recursive-edit)
            (kill-emacs 0))
          (add-hook 'window-setup-hook
                    #'neomacs--test-exit-startup-recursive-edit))
        "#,
    )
    .expect("startup exit helper should install");
    let top_level = eval.builtin_var_value_by_name("top-level");
    tracing::info!("top-level variable before startup: {:?}", top_level);

    let _input = neovm_core::host_input::HostInputPublisher::install(eval);

    eval.init_input_system();

    let result = neovm_core::emacs_core::keyboard::recursive_edit(eval);
    // Retract the temporary test host-input receiver before `_input` drops so
    // post-startup calls that wait on host input (such as synchronous GUI
    // resize settlement) do not observe a disconnected channel and run
    // `handle_display_terminal_disconnect()` -> `delete_input_terminal_noelisp`.
    eval.attach_input_receiver(
        neovm_core::emacs_core::eval::host_input::HostInputReceiver::default(),
    );

    if let Err(other) = result {
        let last_phase = eval
            .builtin_var_value_by_name("neomacs--startup-last-phase")
            .map(|value| format_value_for_diagnostic(&value));
        let last_call = eval
            .builtin_var_value_by_name("neomacs--startup-last-call")
            .map(|value| format_value_for_diagnostic(&value));
        panic!(
            "GNU startup via recursive_edit failed: {other} last-phase={last_phase:?} last-call={last_call:?}"
        );
    }
}

fn maybe_install_startup_phase_trace(eval: &mut Context) {
    if std::env::var("NEOMACS_TRACE_STARTUP_PHASES").unwrap_or_default() != "1" {
        return;
    }
    let trace_dir = Path::new("tmp");
    if let Err(err) = std::fs::create_dir_all(trace_dir) {
        tracing::warn!("startup trace directory creation failed: {err}");
        return;
    }
    let source = r##"
        (progn
          (defvar neomacs--startup-last-phase nil)
          (defvar neomacs--startup-last-call nil)
          (defvar neomacs--startup-trace-active nil)
          (with-temp-buffer
            (write-region (point-min) (point-max)
                          "./tmp/neomacs-startup-phases.trace" nil 'silent))
          (defun neomacs--startup-trace-around (name orig &rest args)
            (if neomacs--startup-trace-active
                (apply orig args)
              (let ((neomacs--startup-trace-active t))
                (setq neomacs--startup-last-phase name)
                (setq neomacs--startup-last-call (cons name args))
                (with-temp-buffer
                  (insert (format "enter %S %S\n" name args))
                  (append-to-file (point-min) (point-max)
                                  "./tmp/neomacs-startup-phases.trace"))
                (prog1
                    (apply orig args)
                  (with-temp-buffer
                    (insert (format "leave %S\n" name))
                    (append-to-file (point-min) (point-max)
                                    "./tmp/neomacs-startup-phases.trace"))))))
          (dolist (fn '(set-locale-environment
                        handle-args-function
                        x-handle-args
                        x-open-connection
                        create-default-fontset
                        create-fontset-from-fontset-spec
                        create-fontset-from-x-resource
                        neomacs--setup-cursor-blink
                        neomacs--setup-animations
                        pixel-scroll-precision-mode
                        frame-initialize
                        startup--setup-quote-display
                        normal-erase-is-backspace-setup-frame
                        tty-register-default-colors
                        startup--load-user-init-file
                        custom-reevaluate-setting
                        tty-run-terminal-initialization
                        display-startup-echo-area-message
                        command-line-1
                        display-startup-screen
                        frame-notice-user-settings))
            (when (fboundp fn)
              (advice-add fn :around
                          (eval `(lambda (orig &rest args)
                                   (apply #'neomacs--startup-trace-around
                                          ',fn orig args)))))))
    "##;
    if let Err(err) = eval.eval_str(source) {
        tracing::warn!("startup trace helper install failed: {err:?}");
    }
}

fn publish_gui_frame(
    evaluator: &mut Context,
    frame_tx: &neomacs_display_runtime::thread_comm::FrameSender,
    render_waker: Option<&GuiEventLoopWaker>,
) {
    if evaluator.has_mode_line_display_flow() {
        return;
    }
    evaluator.setup_thread_locals();
    sync_selected_gui_chrome_state(evaluator);
    if !throw_on_input_active(evaluator) {
        // Call site 1 (GNU `prepare_menu_bars`, `src/xdisp.c:14265-14294`):
        // update frame titles before window layout when `windows_or_buffers_changed`
        // or `update_mode_lines` applies to the frame.
        sync_prepare_menu_bars_gui_frame_titles(evaluator);
    }
    if evaluator.has_mode_line_display_flow() {
        return;
    }

    let forest = evaluator.frame_manager().render_frame_forest(
        neovm_core::window::RenderFrameScope::AllNativeWindowTrees,
        neovm_core::window::RenderFrameVisibility::VisibleOnly,
    );

    let mut sent_any = false;
    for node in forest
        .into_iter()
        .flat_map(|tree| tree.frames_bottom_to_top)
    {
        let selected_mode_line_dirty_before =
            evaluator.selected_window_wants_mode_line_update(node.frame_id);
        // GNU `redisplay_window` runs `display_mode_lines` (`xdisp.c:21446`)
        // before `update_frame_tool_bar` (`xdisp.c:21535`), scroll bars, and
        // `gui_consider_frame_title` (`xdisp.c:21550`), and only checks
        // `FRAME_GARBAGED_P` afterwards (`xdisp.c:17971`).
        // GNU `hscroll_window_tree` (src/xdisp.c:16603) runs on the desired
        // matrix this layout just built and the frame is redisplayed (up to
        // `MAX_HSCROLL_RETRIES`, xdisp.c:17344) while a window's hscroll
        // changes.
        let prepared = frame_layout::lay_out_with_hscroll_retry(
            evaluator,
            |evaluator| {
                frame_layout::layout_frame_display_state(
                    evaluator,
                    node.frame_id,
                    frame_layout::FrameLayoutPurpose::Redisplay,
                )
            },
            |_| vec![node.frame_id],
            |evaluator, prepared| {
                let (ticket, _) = prepared.into_submission();
                ticket.discard(evaluator);
            },
        );
        if evaluator.has_mode_line_display_flow() {
            if let Some(prepared) = prepared {
                let (ticket, _) = prepared.into_submission();
                ticket.discard(evaluator);
            }
            break;
        }
        note_redisplayed_linux_tool_bar(evaluator, node.frame_id);
        note_redisplayed_macos_tool_bar(evaluator, node.frame_id);
        note_redisplayed_linux_scroll_bars(evaluator, node.frame_id);
        // Call site 2 (GNU `redisplay_window`, `src/xdisp.c:21496, 21550`):
        // when the frame's selected window updated its mode line, consider the
        // frame title after `display_mode_lines` and `update_frame_tool_bar`
        // and before any `FRAME_GARBAGED_P` retry abort.
        let update_mode_line = selected_mode_line_dirty_before
            || prepared
                .as_ref()
                .is_some_and(|display| display.selected_window_chrome_generated());
        if update_mode_line && !throw_on_input_active(evaluator) {
            sync_gui_frame_title(evaluator, node.frame_id);
        }
        if evaluator.has_mode_line_display_flow() {
            if let Some(prepared) = prepared {
                let (ticket, _) = prepared.into_submission();
                ticket.discard(evaluator);
            }
            break;
        }
        // GNU xdisp.c:17971-17973: when toolkit toolbar/scrollbar realization
        // or a Lisp hook inside layout garbages the frame mid-pass, discard the
        // prepared frame and abort before presenting ONLY while garbaged retry
        // budget remains. Once at the cap, present every remaining frame and
        // clear `garbaged` (GNU xdisp.c:18003).
        if evaluator.is_redisplay_pass_active()
            && evaluator.garbaged_retry_budget_remaining() > 0
            && evaluator.frame_garbaged(node.frame_id)
        {
            if let Some(prepared) = prepared {
                let (ticket, _) = prepared.into_submission();
                ticket.discard(evaluator);
            }
            break;
        }
        let Some(prepared) = prepared else {
            continue;
        };
        // GNU xdisp.c:18003: clear `f->garbaged` as each frame is presented
        // (including at the garbaged retry cap so no frame remains garbaged).
        evaluator.clear_frame_garbaged(node.frame_id);
        let (ticket, display_state) = prepared.into_submission();
        match frame_tx.submit(display_state) {
            Ok(superseded) => {
                if let Some(old) = superseded {
                    old.discard(evaluator);
                }
                sent_any = true;
            }
            Err(error) => {
                ticket.discard(evaluator);
                tracing::debug!(
                    "discarded GUI presentation because render submission failed: {error}"
                );
            }
        }
    }

    if sent_any && let Some(waker) = render_waker {
        waker.wake();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "tests/rows_query_admission_test.rs"]
mod rows_query_admission_test;
