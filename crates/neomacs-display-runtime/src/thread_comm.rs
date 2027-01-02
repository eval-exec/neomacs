//! Thread communication infrastructure for two-thread architecture.
//!
//! Provides channels between the evaluator and render threads. Input wakeups
//! are owned by the evaluator's cross-platform wait notifier after the input
//! bridge queues a converted event.

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use neomacs_display_protocol::menu::MenuBarGeneration;
use neomacs_display_protocol::{ImageFontContext, WheelTravel};
use neovm_display_identity::FrameId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod command_projection;
pub use command_projection::{RenderCommandSender, SendTimeoutOutcome};

mod frame_mailbox;
mod frame_opacity;
pub use frame_mailbox::{FrameReceiver, FrameSender, QueuedPresentation, SupersededPresentation};
pub use frame_opacity::FrameOpacityState;
use neomacs_display_protocol::{
    ImageColorContext, ImageId, ImageLoadToken, ImageMaskPolicy, ImageRealization, ImageRotation,
    ImageSizeSpec, SelectionOwner, VideoId,
};
pub use neomacs_display_protocol::{
    ImageStateEvent, MenuBarItem, PopupMenuItem, TabBarItem, ToolBarImageSource, ToolBarItem,
    ToolBarItemType, VisualConfig,
};
use neomacs_video_model::{PlaybackAction, VideoDiagnostics, VideoOpenRequest};
use neovm_core::window::GuiFrameGeometryHints;
use neovm_core::window::GuiResizeRequestId;
pub use neovm_core::window::{WindowIconifyTransition, WindowMoveNotify};

/// Selection addressed by a clipboard request.
///
/// `Clipboard` is always the system clipboard.  `Primary` is the X11 or
/// Wayland primary selection on Linux and a process-local store elsewhere,
/// matching GNU w32's Lisp property.  GNU NS instead uses a named pasteboard
/// and can observe foreign ownership; the clipboard runtime documents that
/// explicit divergence beside its process-local state.
pub use neomacs_display_protocol::SelectionName as ClipboardSelection;

/// Monitor information transported from the frontend to the evaluator.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// Unique within one snapshot.
    pub id: neomacs_display_protocol::monitor::MonitorId,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Optional usable workarea `[x, y, width, height]` in the same coordinate
    /// convention as `(x, y, width, height)` (for example macOS `visibleFrame`
    /// excluding menu bar and Dock). Falls back to full monitor geometry when `None`.
    pub workarea: Option<[i32; 4]>,
    pub scale: f64,
    pub width_mm: i32,
    pub height_mm: i32,
    pub name: Option<String>,
}

/// Frame-local logical coordinates shared by one pointer action and its
/// presentation-qualified target. Keeping the coordinates here prevents the
/// semantic hit and raw action from disagreeing about where the input occurred.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerPosition {
    pub x: f32,
    pub y: f32,
    pub target_frame_id: u64,
    /// When the window handler got the event. Lisp may read it much later.
    pub time: neomacs_display_protocol::frame_time::EventTime,
}

/// How a pointer position relates to the immutable presentation on screen.
///
/// `Unpresented` is explicit for exposed/native surface area. A producer cannot
/// accidentally omit presentation state from a pointer action.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerTarget {
    Presented {
        presentation: u64,
        hit: Option<neomacs_display_protocol::PresentedHit>,
    },
    Unpresented,
}

/// The unit carried by a scroll delta. This replaces the invalid state where a
/// boolean precision flag can disagree with the meaning of the numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollDelta {
    Lines {
        x: f32,
        y: f32,
        /// The distance before rounding, where the platform reports one.
        travel: Option<WheelTravel>,
    },
    Pixels {
        x: f32,
        y: f32,
    },
}

/// Pointer action interpreted at one [`PointerPosition`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerAction {
    Button {
        button: u32,
        pressed: bool,
        modifiers: u32,
    },
    Move {
        modifiers: u32,
    },
    Scroll {
        delta: ScrollDelta,
        modifiers: u32,
    },
    Pinch {
        dx: f64,
        dy: f64,
        scale: f64,
        angle: f64,
        modifiers: u32,
    },
    /// End of a touch/trackpad scroll gesture (GNU `TOUCH_END_EVENT`), used on
    /// macOS when `ns-use-mwheel-momentum` is `nil` so `pixel-scroll-precision-mode`
    /// can start Lisp kinetic momentum.
    TouchEnd,
}

/// Atomic display-to-evaluator pointer input.
///
/// The transport has one variant for native move, button, and scroll actions,
/// so target qualification cannot be sent, reordered, or forgotten separately.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedPointerInput {
    pub position: PointerPosition,
    pub target: PointerTarget,
    pub action: PointerAction,
}

/// Input event from render thread to Emacs
#[derive(Debug, Clone)]
pub enum InputEvent {
    Tracked {
        receipt: neomacs_display_protocol::input_progress::InputDelivery,
        event: Box<InputEvent>,
    },
    /// Diagnostic token paired with one actual command event.
    Observed {
        token: neomacs_display_protocol::input_latency::InputToken,
        event: Box<InputEvent>,
    },
    /// Bytes read directly from a Unix TTY.
    ///
    /// This transport fact deliberately carries no terminal-sequence or
    /// modifier interpretation.  The evaluator applies
    /// `keyboard-coding-system` and `input-decode-map` in input order.
    RawTtyBytes {
        bytes: Vec<u8>,
        emacs_frame_id: u64,
    },
    Key {
        key: neovm_core::keyboard::FrontendKey,
        modifiers: u32,
        pressed: bool,
        /// Emacs frame_id of the window that produced the key event
        emacs_frame_id: u64,
    },
    /// Application-menu Quit, independent of a physical keyboard chord.
    ///
    /// GNU's NS backend posts KEY_NS_POWER_OFF on the selected frame
    /// (`nsterm.m:6588-6604`). System termination remains a separate native
    /// delegate decision, including the `ns-confirm-quit` policy.
    ApplicationQuit {
        /// Emacs frame associated with the native application-menu action.
        emacs_frame_id: u64,
    },
    /// Application-menu Preferences, independent of a physical keyboard chord.
    ///
    /// GNU's NS backend posts KEY_NS_SHOW_PREFS on the selected frame
    /// (`nsterm.m:6375-6385`), which `ns-win.el:189,202` reads as the non-key
    /// `ns-show-prefs` event.
    ApplicationShowPreferences {
        /// Emacs frame associated with the native application-menu action.
        emacs_frame_id: u64,
    },
    /// A local document URL opened by the operating system.
    ApplicationOpenFile {
        path: String,
    },
    PositionedPointer(PositionedPointerInput),
    /// The user used a scroll bar. The bar takes the pointer, so no
    /// [`Self::PositionedPointer`] reports the same press or motion.
    ScrollBar {
        event: neomacs_display_protocol::ScrollBarEvent,
        modifiers: u32,
        emacs_frame_id: u64,
        time: neomacs_display_protocol::frame_time::EventTime,
    },
    WindowResize {
        width: u32,
        height: u32,
        /// Physical device pixels per logical Emacs pixel.
        scale_factor: f64,
        /// Emacs frame_id of the window that resized
        emacs_frame_id: u64,
    },
    /// A synchronous native request returned its final allocation, which may
    /// differ from its requested size. Published after the actual resize.
    WindowResizeRequestCompleted {
        request_id: GuiResizeRequestId,
        emacs_frame_id: u64,
    },
    /// Native window outer top-left position changed (in Emacs display pixels:
    /// macOS points on AppKit, physical pixels on X11).
    WindowMoved {
        x: i32,
        y: i32,
        emacs_frame_id: u64,
        notify: WindowMoveNotify,
    },
    /// Native window fullscreen/maximized state changed externally or via WM.
    WindowFullscreenChanged {
        mode: WindowFullscreenMode,
        emacs_frame_id: u64,
    },
    /// Native OS iconification state changed (minimized or restored from taskbar/WM).
    WindowIconifyChanged {
        transition: WindowIconifyTransition,
        emacs_frame_id: u64,
    },
    /// Native OS window decoration insets changed (in logical Emacs pixels:
    /// e.g. macOS 32 px overlay title bar on decorated frames vs 0 on
    /// undecorated or fullscreen frames).
    WindowFrameInsetsChanged {
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
        tool_bar_height: u32,
        emacs_frame_id: u64,
    },
    WindowClose {
        /// Emacs frame_id of the window being closed
        emacs_frame_id: u64,
    },
    /// Native input-method preedit update (GNU `PREEDIT_TEXT_EVENT`,
    /// `src/keyboard.c:4306, 7297-7298`, `src/gtkutil.c:6412-6447`).
    ///
    /// `text` is `Some(preedit)` while composing and `None` when composition
    /// ends (`Commit`, empty `Preedit`, `Disabled`, or focus loss).
    /// `cursor_range` is winit's UTF-8 byte range into `text`, if provided.
    ImePreedit {
        text: Option<String>,
        cursor_range: Option<(usize, usize)>,
        emacs_frame_id: u64,
    },
    /// The native graphical display connection closed (render loop exited,
    /// e.g. Wayland/X11 compositor disconnect).
    ///
    /// Distinct from [`InputEvent::WindowClose`]: GNU `x_connection_closed`
    /// (`src/xterm.c:26745`) retires only the lost display's frames and
    /// terminal via `noelisp` without dispatching `handle-delete-frame` onto
    /// another terminal's frame.
    DisplayDisconnected,
    WindowFocus {
        focused: bool,
        /// Emacs frame_id of the window that gained/lost focus
        emacs_frame_id: u64,
    },
    /// Monitor configuration changed on the active terminal.
    MonitorsChanged {
        monitors: Vec<MonitorInfo>,
    },
    /// The wgpu device was lost (user shader hang → driver reset) and the
    /// render thread rebuilt its GPU state from scratch. Every renderer-side
    /// media object (decoded images, videos, webkit textures, shader
    /// surfaces, the frame post shader) is gone; the evaluator must
    /// re-resolve them and force a full redisplay.
    DisplayReset,
    /// Backend-neutral embedded-browser lifecycle and page event.
    WebView(neomacs_webview::WebViewEvent),
    /// Image decoding completed or renderer residency was lost.
    ImageStateChanged {
        event: ImageStateEvent,
    },
    /// A shader surface failed to build on the render thread AFTER the Lisp
    /// thread's naga pre-validation accepted it (the naga-accepts /
    /// wgpu-rejects edge, e.g. a device limit). Carries the surface id and the
    /// renderer's error so the evaluator can surface it to Lisp instead of the
    /// failure only living in a log line + a silently-blank quad.
    SurfaceCreateFailed {
        id: u32,
        error: String,
    },
    /// A current full-frame shader request passed evaluator-side validation
    /// but was rejected later by the active device or a concurrently changed
    /// quality policy. The evaluator reports this through
    /// `neomacs-frame-shader-error-functions`.
    FrameShaderFailed {
        error: String,
    },
    /// A native video playback session entered a terminal failure state on the
    /// render thread (for example decoder negotiation, missing plugin, or
    /// surface import failure). The evaluator reports this through
    /// `neomacs-video-error-functions`.
    VideoFailed {
        id: VideoId,
        error: String,
    },
    /// Terminal creation failed after the evaluator reserved its typed ID.
    #[cfg(feature = "neo-term")]
    TerminalCreateFailed {
        id: crate::terminal::TerminalId,
        error: String,
    },
    /// Terminal child process exited
    #[cfg(feature = "neo-term")]
    TerminalExited {
        id: crate::terminal::TerminalId,
    },
    /// Terminal title changed
    #[cfg(feature = "neo-term")]
    TerminalTitleChanged {
        id: crate::terminal::TerminalId,
        title: String,
    },
    /// Popup menu selection made (index into menu items, -1 = cancelled)
    MenuSelection {
        index: i32,
        token: Option<neomacs_display_protocol::menu::MenuToken>,
    },
    /// File(s) dropped onto a frame window.
    ///
    /// Carries the same presentation-qualified `(position, target)` pair as
    /// [`PositionedPointerInput`] so the evaluator resolves the drop location
    /// against the immutable displayed presentation (mirroring GNU's
    /// `make_lispy_position` in `src/keyboard.c`, `DRAG_N_DROP_EVENT`) rather
    /// than bare root-surface coordinates.
    FileDrop {
        paths: Vec<String>,
        position: PointerPosition,
        target: PointerTarget,
    },
    /// Text dropped onto a GUI frame, positioned as [`Self::FileDrop`] is.
    TextDrop {
        text: String,
        position: PointerPosition,
        target: PointerTarget,
    },
    /// Toolbar button clicked (index into toolbar items)
    ToolBarClick {
        index: i32,
        emacs_frame_id: u64,
    },
    /// Pointer observation resolved against an immutable displayed presentation.
    PresentedPointer {
        presentation: u64,
        interaction: u32,
        pressed: bool,
        button: u8,
        x: f32,
        y: f32,
        emacs_frame_id: u64,
        time: neomacs_display_protocol::frame_time::EventTime,
    },
    /// Renderer installed this presentation as its drawing and hit-test source.
    /// This editor-snapshot lifetime event is neither GPU submission nor native
    /// display confirmation. Ingestion emits it independently of frame pacing.
    PresentationActivated {
        presentation: u64,
        emacs_frame_id: u64,
    },
    /// Renderer rejected or superseded this presentation before activation.
    PresentationDiscarded {
        presentation: u64,
        emacs_frame_id: u64,
    },
    /// Renderer no longer displays or generates hits for this presentation.
    PresentationRetired {
        presentation: u64,
    },
    /// Menu bar item clicked. `menu_x` is the Emacs menu-bar column used by
    /// legacy Lisp paths; `key` is the exact rendered top-level menu key; and
    /// `anchor` is the frame-local logical-pixel rectangle used by the native
    /// popup renderer.
    MenuBarClick {
        request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
        index: i32,
        key: String,
        menu_x: f32,
        anchor: PopupAnchorRect,
        emacs_frame_id: u64,
        time: neomacs_display_protocol::frame_time::EventTime,
    },
    /// Selection of an item from macOS's native global `NSMenu` bar.
    NativeMenuBarSelection {
        generation: MenuBarGeneration,
        frame_id: FrameId,
        pane_key: String,
        item_id: u32,
    },
    /// Lazy refresh requested by AppKit's `-[NSMenuDelegate menuNeedsUpdate:]`.
    NativeMenuBarRefreshRequest {
        generation: MenuBarGeneration,
        frame_id: FrameId,
        pane_key: Option<String>,
        reply_tx: crossbeam_channel::Sender<neomacs_display_protocol::menu::NativeMenuBarSnapshot>,
    },
    /// Another client or the compositor took SELECTION away from this process.
    SelectionLost {
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
    },
    /// The native selection owner needs the live Lisp value for SELECTION
    /// converted now to answer an external request (marker/overlay values).
    SelectionRefreshRequest {
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
        reply: crossbeam_channel::Sender<Option<Arc<neomacs_display_protocol::SelectionOfferData>>>,
    },
    /// The render loop applied a plan that removed the items of `generation`
    /// from `[NSApp mainMenu]`: a recompute, or a cleared bar (GH #983 N2).
    NativeMenuBarItemsDiscarded {
        generation: MenuBarGeneration,
    },
    /// Selection of an item from a macOS window's native `NSToolbar`.
    NativeToolBarSelection {
        generation: u64,
        frame_id: u64,
        item_id: u32,
        modifiers: u32,
    },
    /// AppKit toolbar visibility toggle (`toggleToolbar:` / `NSWindowToolbarButton`,
    /// GNU `src/nsterm.m:9245-9256` -> `KEY_NS_TOGGLE_TOOLBAR` -> `ns-toggle-toolbar`).
    NativeToolBarToggle {
        emacs_frame_id: u64,
    },
}

pub type PopupAnchorRect = neomacs_display_protocol::Rect;

/// Frame reference in commands flowing from Emacs to the render thread.
///
/// Replaces raw `u64` `emacs_frame_id` — no sentinel values.
/// Matches GNU Emacs convention: 0 is never a valid frame ID
/// (`frame_next_id = 1` in GNU Emacs `frame.c:343`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRef {
    /// Route to the primary frame (resolved at render-time).
    Primary,
    /// Route to a specific frame by its Emacs-assigned ID.
    Frame(u64),
}

impl FrameRef {
    pub const fn raw_id(&self) -> u64 {
        match self {
            Self::Primary => 0,
            Self::Frame(id) => *id,
        }
    }
}

impl From<FrameRef> for u64 {
    fn from(f: FrameRef) -> u64 {
        f.raw_id()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFullscreenMode {
    None,
    Fullboth,
    Fullscreen,
    Fullwidth,
    Fullheight,
    Maximized,
}

/// Native-window projection of GNU's visible/iconified/invisible frame state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowVisibility {
    Visible,
    Iconified,
    Invisible,
}

impl WindowVisibility {
    pub(crate) const fn is_visible_or_iconified(self) -> bool {
        matches!(self, Self::Visible | Self::Iconified)
    }
}

impl From<neovm_core::window::FrameVisibility> for WindowVisibility {
    fn from(visibility: neovm_core::window::FrameVisibility) -> Self {
        match visibility {
            neovm_core::window::FrameVisibility::Visible => Self::Visible,
            neovm_core::window::FrameVisibility::Iconified => Self::Iconified,
            neovm_core::window::FrameVisibility::Invisible => Self::Invisible,
        }
    }
}

/// Lifecycle commands for the render thread.
#[derive(Debug)]
pub enum LifecycleCommand {
    /// Shutdown the render thread
    Shutdown,
    /// Suspend the active TTY frontend.
    SuspendTty,
    /// Resume the active TTY frontend.
    ResumeTty,
    /// Execute a cooperative main-thread task (e.g. a macOS AppKit/WebKit
    /// dynamic module entry point that must run on OS Thread 0).
    RunMainThreadTask(neomacs_display_protocol::MainThreadTask),
    /// Wake a main-thread pump blocked in [`MainThreadPump::pump_until_ready`]
    /// after the evaluator thread finishes an `emacs_env` RPC callback.
    WakeMainThreadPump,
}

/// What GNU `icon-type` asks one native window to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowIconCommand {
    /// The application SVG (X11/PGTK `t`, Windows/NS `nil`).
    Default,
    /// A resolved file path. Decode failure keeps the previous icon.
    File(String),
    /// Windows standard system icon (`w32_bitmap_icon`, typed end-to-end).
    WindowsStandard(neovm_core::emacs_core::WindowsStandardIcon),
}

/// A request about the stacking order of the native top-level windows.
#[derive(Debug)]
pub enum FrameStackingRequest {
    /// List the top-level frames, topmost first, or `None` when the active
    /// platform backend does not expose global top-level Z-order (e.g. Wayland).
    Query {
        reply: crossbeam_channel::Sender<Option<Vec<u64>>>,
    },
    /// Put `frame`'s window directly above or below `sibling`'s.
    Restack {
        frame: FrameRef,
        sibling: FrameRef,
        above: bool,
    },
    /// Put `frame`'s window in front of the others and, with `focus`, make it
    /// the key window (`raise-frame`).
    Raise { frame: FrameRef, focus: bool },
    /// Put `frame`'s window behind the others (`lower-frame`).
    Lower { frame: FrameRef },
}

/// Window and chrome management commands.
#[derive(Debug)]
pub enum WindowCommand {
    /// Wake presentation after a synchronous CPU opacity control operation.
    RefreshFrameOpacity,
    /// Consume the latest complete auxiliary coverage snapshot for this frame.
    PublishScrollCoverage {
        frame: neomacs_display_protocol::DisplayFrameId,
    },
    /// Paint an evaluator-resolved viewport while canonical layout is pending.
    ScrollPreview(neomacs_display_protocol::scroll_coverage::ResolvedScrollIntent),
    /// Scroll blit pixels within pixel buffer
    ScrollBlit {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        from_y: i32,
        to_y: i32,
        bg_r: f32,
        bg_g: f32,
        bg_b: f32,
    },
    /// Change the mouse pointer cursor shape (arrow, hand, ibeam, etc.) for a
    /// specific GUI frame window.
    SetMouseCursor { frame: FrameRef, cursor_type: i32 },
    /// Warp (move) the mouse pointer to given pixel position within a specific
    /// GUI frame window.
    WarpMouse { frame: FrameRef, x: i32, y: i32 },
    /// Set the title for a specific GUI frame window.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    SetFrameWindowTitle { frame: FrameRef, title: String },
    /// Set the file whose icon the title bar shows; an empty name shows none.
    /// `frame.raw_id() == 0` is the primary window. Only macOS has the icon.
    SetFrameRepresentedFile { frame: FrameRef, file: String },
    /// Apply GNU `icon-type` to one top-level window.
    /// `frame.raw_id() == 0` is the primary window.
    SetFrameWindowIcon {
        frame: FrameRef,
        icon: WindowIconCommand,
    },
    /// The NS window variables at a point in the command order, stamped with a
    /// monotonic revision so stale frames cannot overwrite newer values.
    #[cfg(target_os = "macos")]
    SetNsSettings(neomacs_display_protocol::NsSettingsSnapshot),
    /// Set fullscreen/maximized state for a GUI frame window.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    /// `style` carries the `ns-use-native-fullscreen` preference captured when
    /// Lisp requested fullscreen so an older frame cannot race with it.
    SetWindowFullscreen {
        frame: FrameRef,
        mode: WindowFullscreenMode,
        style: neomacs_display_protocol::NsFullscreenStyle,
    },
    /// Show or hide the window manager's title bar and border -- the
    /// `undecorated` frame parameter.
    SetWindowDecorations { frame: FrameRef, decorated: bool },
    /// Show or hide the platform window's mouse pointer for a specific GUI
    /// frame (`frame_make_pointer_invisible` / `frame_make_pointer_visible`,
    /// GNU `src/frame.c:6973-6998`).
    SetFramePointerVisible { frame: FrameRef, visible: bool },
    /// Apply the complete visibility state to a specific GUI frame window.
    SetWindowVisibility {
        frame: FrameRef,
        visibility: WindowVisibility,
    },
    /// Perform a macOS NSApplication hide/unhide/activate/hide-others action
    /// (`ns-hide-emacs` / `ns-hide-others`, GNU `src/nsfns.m:2161-2201`).
    NsHideApplication {
        action: neomacs_display_protocol::NsApplicationHideAction,
    },
    /// Run a modal macOS `NSOpenPanel` / `NSSavePanel` (`ns-read-file-name`,
    /// GNU `src/nsfns.m:1758-1883`) on the AppKit main thread and send back
    /// the chosen path (`Some(path)`) or `None` if cancelled.
    NsRunFilePanel {
        request: neomacs_display_protocol::NsFilePanelRequest,
        reply: crossbeam_channel::Sender<Option<String>>,
    },
    /// Show a modeless macOS panel (`ns-popup-color-panel` /
    /// `ns-show-character-palette`, GNU `src/nsfns.m:1705-1713, 3745-3756`).
    NsShowPanel {
        panel: neomacs_display_protocol::NsPanelKind,
    },
    /// Let the user select a font (`x-select-font`, GNU `src/nsfns.m:1688`).
    /// The reply is `None` when the user cancels.
    #[cfg(target_os = "macos")]
    NsSelectFont {
        font: neomacs_display_protocol::NsFontRequest,
        reply: crossbeam_channel::Sender<Option<neomacs_display_protocol::NsFontChoice>>,
    },
    /// Change the Dock icon (`ns-badge`, `ns-request-user-attention` and
    /// `ns-progress-indicator`, GNU `src/nsfns.m:3779-3903`).
    #[cfg(target_os = "macos")]
    NsDock(neomacs_display_protocol::NsDockRequest),
    /// Run an AppleScript (`ns-do-applescript`, GNU `src/nsfns.m:2454-2510`).
    /// The reply is `None` when the script fails.
    #[cfg(target_os = "macos")]
    NsRunAppleScript {
        source: String,
        reply: crossbeam_channel::Sender<Option<neomacs_display_protocol::NsAppleScriptValue>>,
    },
    /// Perform a macOS service (`ns-perform-service`, GNU
    /// `src/nsfns.m:2356-2380`).
    #[cfg(target_os = "macos")]
    NsPerformService {
        service: String,
        text: Option<String>,
        reply: crossbeam_channel::Sender<neomacs_display_protocol::NsServiceResult>,
    },
    /// Query or change the stacking order of top-level windows
    /// (`frame-list-z-order` / `frame-restack`, `ns-frame-*`, `x-frame-*`,
    /// `w32-frame-*`).
    FrameStacking(FrameStackingRequest),
    /// Query the live OS pointer position in Emacs display coordinates relative
    /// to `frame`'s display/screen (`(0, 0)` at top-left), matching GNU
    /// `x-mouse-absolute-pixel-position` (`src/xfns.c:7205-7228`),
    /// `ns-mouse-absolute-pixel-position` (`src/nsfns.m:3726-3743`), and
    /// `w32-mouse-absolute-pixel-position` (`src/w32fns.c:9697-9712`).
    QueryMouseAbsolutePixelPosition {
        frame: FrameRef,
        reply: crossbeam_channel::Sender<Option<(i64, i64)>>,
    },
    /// Warp the live OS pointer to Emacs display coordinates `(x, y)` relative
    /// to `frame`'s display/screen, matching GNU
    /// `x-set-mouse-absolute-pixel-position` (`src/xfns.c:7230-7268`),
    /// `ns-set-mouse-absolute-pixel-position` (`src/nsfns.m:3684-3724`), and
    /// `w32-set-mouse-absolute-pixel-position` (`src/w32fns.c:9714-9740`).
    SetMouseAbsolutePixelPosition {
        frame: FrameRef,
        x: i64,
        y: i64,
        reply: crossbeam_channel::Sender<bool>,
    },
    /// Update macOS's native global screen menu bar (`[NSApp setMainMenu:]`).
    UpdateNativeMenuBar {
        snapshot: neomacs_display_protocol::menu::NativeMenuBarSnapshot,
    },
    /// Update a macOS top-level window's native external `NSToolbar`.
    UpdateNativeToolBar {
        snapshot: neomacs_display_protocol::tool_bar::NativeToolBarSnapshot,
    },
    /// Move a GUI frame's outer window, in Emacs pixels.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    SetWindowPosition {
        frame: FrameRef,
        placement: neomacs_display_protocol::WindowPlacement,
    },
    /// Request resizing a specific GUI frame window.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    ResizeWindow {
        frame: FrameRef,
        width: u32,
        height: u32,
        geometry_hints: GuiFrameGeometryHints,
        resize_request_id: Option<GuiResizeRequestId>,
    },
    /// Update geometry hints for a specific GUI frame window.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    SetFrameGeometryHints {
        frame: FrameRef,
        geometry_hints: GuiFrameGeometryHints,
    },
    /// Set the native window appearance (`ns-appearance` frame parameter).
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    SetFrameAppearance {
        frame: FrameRef,
        appearance: neomacs_display_protocol::NativeWindowAppearance,
    },
    /// Set whether the native titlebar appears transparent (`ns-transparent-titlebar`).
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    SetFrameTransparentTitlebar { frame: FrameRef, transparent: bool },
    /// Create a new OS window for a top-level Emacs frame
    CreateWindow {
        frame: FrameRef,
        width: u32,
        height: u32,
        title: String,
        geometry_hints: GuiFrameGeometryHints,
        /// GNU's `x-no-window-manager`: create the window override-redirect so a
        /// window manager never adopts Emacs's own frames as clients.
        override_redirect: bool,
        visibility: WindowVisibility,
        /// False for a frame created with a non-nil `undecorated` parameter.
        decorated: bool,
        /// Optional initial linear frame background + alpha for pre-reveal native
        /// window styling before the first GPU frame arrives.
        background: Option<neomacs_display_protocol::Color>,
    },
    /// Associate the already-created primary OS window with its real Emacs frame ID.
    AdoptPrimaryFrame { frame: FrameRef },
    /// Destroy an OS window for a top-level Emacs frame
    DestroyWindow { frame: FrameRef },
    /// Mark a child frame visible again.
    ShowChildFrame { frame: FrameRef },
    /// Remove a child frame (sent when frame is deleted, unparented, or hidden)
    RemoveChildFrame { frame: FrameRef },
    /// Request window attention (urgency hint / taskbar flash) for a specific
    /// GUI frame window.
    RequestAttention { frame: FrameRef, urgent: bool },
    /// Ring the bell for a frame (GNU `ring_bell_hook`).
    RingBell {
        frame: FrameRef,
        style: neomacs_display_protocol::bell::BellStyle,
    },
    /// Activate or retarget logical focus for a GUI frame (GNU `x-focus-frame`).
    FocusWindow {
        target: WindowFocusTarget,
        activation: WindowFocusActivation,
    },
}

/// Logical target of a [`WindowCommand::FocusWindow`] request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFocusTarget {
    /// Focus a top-level GUI frame directly.
    /// `frame.raw_id() == 0` also targets the adopted primary window.
    TopLevel { frame: FrameRef },
    /// Focus a child frame composited inside `root_frame`'s native window.
    Child {
        root_frame: FrameRef,
        child_frame: FrameRef,
    },
}

impl WindowFocusTarget {
    pub const fn frame_id(self) -> u64 {
        match self {
            Self::TopLevel { frame } => frame.raw_id(),
            Self::Child { child_frame, .. } => child_frame.raw_id(),
        }
    }

    pub const fn root_frame_id(self) -> u64 {
        match self {
            Self::TopLevel { frame } => frame.raw_id(),
            Self::Child { root_frame, .. } => root_frame.raw_id(),
        }
    }
}

/// Whether [`WindowCommand::FocusWindow`] should also ask the OS to activate
/// the owning native window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFocusActivation {
    /// Request OS-level window activation (`Window::focus_window`).
    ActivateNative,
    /// Make the owning native window the key window, where it is in the
    /// stacking order and without activating the application. Only AppKit
    /// separates the two.
    KeyWindowOnly,
    /// Update logical input focus within the owning native window without
    /// issuing an OS activation request (X11 `NOACTIVATE`).
    LogicalOnly,
}

/// Typed commands for one stable compositor-owned video session.
///
/// This is intentionally a single state-machine command instead of separate
/// loosely-related asset variants. Adding a playback operation now makes the
/// render-thread match exhaustive at compile time.
#[derive(Debug)]
pub enum VideoSessionCommand {
    Open {
        id: VideoId,
        request: VideoOpenRequest,
    },
    Control {
        id: VideoId,
        action: PlaybackAction,
    },
    Close {
        id: VideoId,
    },
    /// Request one coherent renderer-owned path and pool snapshot.
    Diagnostics {
        reply: Sender<Result<VideoDiagnostics, String>>,
    },
    /// Start a fresh observation epoch and acknowledge after every
    /// renderer/native counter has crossed the same boundary. The returned
    /// zero-point snapshot is captured in that same render-thread command, so
    /// callers cannot accidentally subtract post-boundary work.
    BeginMeasurementEpoch {
        reply: Sender<Result<VideoDiagnostics, String>>,
    },
}

/// Content source for a shader surface
/// (`docs/display-engine/SHADER_SURFACES.md`).
#[derive(Debug)]
pub enum SurfaceSource {
    /// User shader source (WGSL or Shadertoy-dialect GLSL) defining
    /// `mainImage`; the render thread composes it with the generated prelude.
    /// `uniforms` carries the named user uniforms in slot order with initial
    /// values; `channel0` optionally names another surface sampled as
    /// `iChannel0`.
    Shader {
        language: neomacs_renderer_wgpu::shader_surface::SurfaceShaderLanguage,
        source: String,
        uniforms: Vec<neomacs_renderer_wgpu::SurfaceUniformInit>,
        channel0: Option<neomacs_renderer_wgpu::shader_surface::SurfaceChannelSource>,
    },
    /// Raw RGBA8 pixels, row-major, tightly packed.
    Pixels { data: Vec<u8> },
}

/// Asset and embedded-content commands.
#[derive(Debug)]
pub enum AssetCommand {
    /// Load image from file (async, ID pre-allocated)
    ImageLoadFile {
        load: ImageLoadToken,
        path: std::path::PathBuf,
        size: ImageSizeSpec,
        rotation: ImageRotation,
        /// Immutable logical/device geometry captured for this load.
        realization: ImageRealization,
        /// Colors used by face-sensitive image formats and image-cache identity.
        colors: ImageColorContext,
        font: ImageFontContext,
        /// XPM `:color-symbols` alist (`src/image.c:6432, 6488-6502`).
        color_symbols: neomacs_display_protocol::ImageColorSymbols,
        /// Backend color-resolution authority for XPM color names and
        /// `:color-symbols` (`src/image.c:6496, 6507`).
        platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
        mask: ImageMaskPolicy,
        /// Whether the renderer may materialize animation this source
        /// computes itself (SVG SMIL). The disabled default is GNU's
        /// behavior: one static frame.
        animation: neomacs_display_protocol::ImageAnimationPolicy,
        frame: neomacs_display_protocol::ImageFrameIndex,
        sequence: neomacs_display_protocol::ImageSequenceId,
        /// The looking frame's resolved GNU `max-image-size`
        /// (`check_image_size`, `src/image.c:1811`). The loader refuses a
        /// source whose encoded header exceeds it before anything is decoded,
        /// so an image GNU would not load is never allocated here either.
        limit: neomacs_display_protocol::ImageSizeLimit,
        /// What GNU calls this image in a failure diagnostic. It is stated by
        /// the request rather than inferred here, because GNU's `:data` arm
        /// names the printed specification and only the evaluator can print
        /// one.
        identity: neomacs_display_protocol::image_diagnostic::ImageLoadIdentity,
    },
    /// Load image from encoded data bytes (PNG, JPEG, SVG, etc.)
    ImageLoadData {
        load: ImageLoadToken,
        data: neovm_core::emacs_core::image_catalog::ImageDataSource,
        /// Pre-encoded OS path for `:base-uri` after GNU `ENCODE_FILE`
        /// (`src/image.c:12012, 12031`), preserving non-UTF-8 Unix bytes.
        encoded_base_uri: Option<std::path::PathBuf>,
        size: ImageSizeSpec,
        rotation: ImageRotation,
        /// Immutable logical/device geometry captured for this load.
        realization: ImageRealization,
        /// Colors used by face-sensitive image formats and image-cache identity.
        colors: ImageColorContext,
        font: ImageFontContext,
        /// XPM `:color-symbols` alist (`src/image.c:6432, 6488-6502`).
        color_symbols: neomacs_display_protocol::ImageColorSymbols,
        /// Backend color-resolution authority for XPM color names and
        /// `:color-symbols` (`src/image.c:6496, 6507`).
        platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
        mask: ImageMaskPolicy,
        /// See [`AssetCommand::ImageLoadFile::animation`].
        animation: neomacs_display_protocol::ImageAnimationPolicy,
        frame: neomacs_display_protocol::ImageFrameIndex,
        sequence: neomacs_display_protocol::ImageSequenceId,
        /// See [`AssetCommand::ImageLoadFile::limit`].
        limit: neomacs_display_protocol::ImageSizeLimit,
        /// See [`AssetCommand::ImageLoadFile::identity`].
        identity: neomacs_display_protocol::image_diagnostic::ImageLoadIdentity,
    },
    /// Load image from raw ARGB32 pixel data
    ImageLoadArgb32 {
        load: ImageLoadToken,
        data: Vec<u8>,
        width: u32,
        height: u32,
        stride: u32,
    },
    /// Load image from raw RGB24 pixel data
    ImageLoadRgb24 {
        load: ImageLoadToken,
        data: Vec<u8>,
        width: u32,
        height: u32,
        stride: u32,
    },
    /// Retire an image after its last render presentation releases it.
    ImageRetire { image: ImageId },
    /// Free one image's texture now, as GNU's `image-flush` does.
    ///
    /// `Fimage_flush` (`src/image.c:2538-2560`) removes the matching images
    /// from the frame cache via `uncache_image`, which frees their pixmaps
    /// immediately; `image-cache-size` observes the drop before the next
    /// redisplay.  This is distinct from [`Self::ImageRetire`], which keeps a
    /// texture drawable until no accepted or queued presentation references
    /// it.
    ImageFlush { image: ImageId },
    /// Drop every retained image texture and chrome icon residency.
    ///
    /// GNU `Fclear_image_cache` (`src/image.c:2436-2478`) frees the selected
    /// frame's (or every window frame's) image cache before returning; the
    /// shared catalog is this frontend's analogue of all frames, so editor
    /// images and tool-bar icons are evicted together.  FILTER nil (selected
    /// frame) and FILTER t (all frames) therefore have the same effect here.
    ClearImageCache {
        /// Admission ticket of the shared decoder at clear time. Decodes
        /// submitted after it were requested after the clear and survive.
        through: u64,
        /// Highest presentation ID issued by the evaluator when the clear ran.
        /// Chrome/toolbar icons remain unrealized until a strictly newer frame
        /// presentation arrives, so stale or pre-clear queued frames cannot
        /// repopulate the cleared image cache before the next redisplay.
        cleared_after_presentation: u64,
    },
    /// Recompute the renderer's retained-image usage and publish it, then
    /// acknowledge.
    ///
    /// `image-cache-size` reads the shared snapshot directly.  After an
    /// invalidation or a synchronous resolve that snapshot is known stale, and
    /// this round-trip is what makes the next read observe GNU's synchronous
    /// cache state instead of the previous frame's.
    PublishImageCacheUsage {
        ack: std::sync::mpsc::SyncSender<()>,
    },
    /// Retire CPU-side animation decoder/compositor state independently of
    /// frame textures.
    ImageSequenceRetire {
        retirement: neomacs_display_protocol::ImageSequenceRetirement,
    },
    /// Debug-only: latch the device-lost flag so the full device-loss
    /// recovery path (GPU rebuild + `InputEvent::DisplayReset`) runs against
    /// a healthy device. Sent by the hidden `neomacs--debug-lose-device`
    /// builtin; never used in production paths.
    DebugSimulateDeviceLoss,
    /// On-demand diagnostic snapshot of the render thread's last-presented
    /// cursor, window, and cursor-context row state for every live frame
    /// (`M-x neomacs-dump-display-state` / `neomacs--frame-snapshot`
    /// `'display-debug`).
    CaptureDisplayDebugState {
        reply:
            crossbeam_channel::Sender<Vec<neomacs_display_protocol::PresentedFrameDebugSnapshot>>,
    },
    /// Backend-neutral embedded-browser operation.
    WebView(neomacs_webview::WebViewCommand),
    /// Create a shader surface (docs/display-engine/SHADER_SURFACES.md)
    SurfaceCreate {
        id: u32,
        source: SurfaceSource,
        width: u32,
        height: u32,
        animate: bool,
        /// Per-surface animation frame-rate cap (`:fps`); `None` = display
        /// refresh. Throttles both the surface's own re-render and the
        /// compositor demand cadence when it is the only active demand.
        fps: Option<u32>,
        /// Whether the media-budget eviction driver may free this surface
        /// under memory pressure. Only the declarative display-spec resolver
        /// sends true: it re-runs on every redisplay walk of a visible spec
        /// and recreates the surface, so eviction is invisible. Imperative
        /// `neomacs-surface-create` ids are held bare by Lisp — evicting one
        /// would blank it permanently — so that path sends false.
        recreatable: bool,
    },
    /// Update one named uniform on a shader surface
    SurfaceSetUniform {
        id: u32,
        name: String,
        value: [f32; 4],
    },
    /// Free a shader surface
    SurfaceFree { id: u32 },
    /// Install (Some, already composed+validated source in the given
    /// language, plus the user uniforms in slot order) or remove (None) the
    /// full-frame post shader
    FrameShaderSet {
        request: FrameShaderRequestId,
        composed: Option<(
            String,
            neomacs_renderer_wgpu::shader_surface::SurfaceShaderLanguage,
            Vec<neomacs_renderer_wgpu::shader_surface::SurfaceUniformInit>,
        )>,
    },
    /// Update one named uniform on the installed full-frame post shader
    /// (cheap; no recompile)
    FrameShaderSetUniform {
        request: FrameShaderRequestId,
        name: String,
        value: [f32; 4],
    },
    /// Open, control, or close a stable video session.
    Video(VideoSessionCommand),
}

/// Terminal commands.
#[cfg(feature = "neo-term")]
#[derive(Debug)]
pub enum TerminalCommand {
    /// Create a terminal
    TerminalCreate {
        id: crate::terminal::TerminalId,
        size: crate::terminal::TerminalGridSize,
        target: crate::terminal::TerminalDisplayTarget,
        shell: Option<String>,
    },
    /// Write input to a terminal
    TerminalWrite {
        id: crate::terminal::TerminalId,
        data: Vec<u8>,
    },
    /// Resize a terminal
    TerminalResize {
        id: crate::terminal::TerminalId,
        size: crate::terminal::TerminalGridSize,
    },
    /// Destroy a terminal
    TerminalDestroy { id: crate::terminal::TerminalId },
    /// Set floating terminal position and opacity
    TerminalSetFloat {
        id: crate::terminal::TerminalId,
        placement: crate::terminal::TerminalFloatPlacement,
    },
}

/// UI overlay commands.
#[derive(Debug)]
pub enum UiCommand {
    PresentTooltip {
        ticket: neomacs_display_protocol::tooltip::TooltipTicket,
        frame: FrameRef,
        request: neomacs_display_protocol::tooltip::TooltipRequest,
    },
    DismissTooltip {
        ticket: neomacs_display_protocol::tooltip::TooltipTicket,
    },
    /// Show a popup menu anchored in the owning frame's logical-pixel space.
    ShowPopupMenu {
        tooltips: Option<neomacs_display_protocol::tooltip::MenuTooltips>,
        request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
        token: neomacs_display_protocol::menu::MenuToken,
        /// Emacs frame_id of the owning top-level frame
        frame: FrameRef,
        placement: neomacs_display_protocol::PopupPlacement,
        items: Vec<PopupMenuItem>,
        title: Option<String>,
        /// Menu face colors (sRGB 0.0-1.0). None = use defaults.
        fg: Option<(f32, f32, f32)>,
        bg: Option<(f32, f32, f32)>,
    },
    /// Hide the active popup menu
    HidePopupMenu {
        token: neomacs_display_protocol::menu::MenuToken,
    },
}

/// Config and styling commands.
#[derive(Debug)]
// This public command enum preserves its established by-value payload API.
// Boxing `VisualConfig` only to narrow the enum would break downstream
// constructors and destructuring code.
#[allow(clippy::large_enum_variant)]
pub enum ConfigCommand {
    /// Desktop font-opening/raster preferences, applied only by Wayland.
    SetFontRenderOptions(neomacs_display_protocol::DesktopFontRenderOptions),
    /// Replace the complete, already validated visual configuration snapshot.
    SetVisualConfig(VisualConfig),
    /// Replace the compiled NS modifier policy (issue #442).
    ///
    /// GNU's `nsterm.m` reads `ns-command-modifier' and friends at every
    /// `keyDown:'; winit cannot read Lisp per event, so the evaluator
    /// compiles the policy once per change (`add-variable-watcher' in
    /// `lisp/term/neo-win.el') and ships it here.  The render thread then
    /// cooks raw physical modifier facts through the same
    /// `EV_MODIFIERS2' arithmetic GNU runs.
    SetModifierPolicy(neomacs_display_protocol::ModifierPolicy),
    /// Toggle scroll indicators and focus ring
    SetScrollIndicators { enabled: bool },
    /// Toggle FPS counter overlay
    SetShowFps { enabled: bool },
    /// Set window corner radius for borderless mode (0 = no rounding)
    SetCornerRadius { radius: f32 },
    /// Set extra spacing (line spacing in pixels, letter spacing in pixels)
    SetExtraSpacing {
        line_spacing: f32,
        letter_spacing: f32,
    },
    /// Configure child frame visual style (drop shadow, rounded corners)
    SetChildFrameStyle {
        corner_radius: f32,
        shadow_enabled: bool,
        shadow_layers: u32,
        shadow_offset: f32,
        shadow_opacity: f32,
    },
}

/// Clipboard requests routed through the display owner to its serialized worker.
///
/// The evaluator may await `reply`, but the Winit event loop only forwards the
/// request and never performs native clipboard I/O itself.
#[derive(Debug)]
pub enum ClipboardCommand {
    SetSelection {
        selection: ClipboardSelection,
        offer: Arc<neomacs_display_protocol::SelectionOfferData>,
        expires_at: Instant,
        reply: Sender<Result<(), neomacs_display_protocol::SelectionError>>,
    },
    ClearSelection {
        selection: ClipboardSelection,
        expires_at: Instant,
        reply: Sender<Result<(), neomacs_display_protocol::SelectionError>>,
    },
    GetSelection {
        selection: ClipboardSelection,
        request: neomacs_display_protocol::SelectionRequest,
        expires_at: Instant,
        reply: Sender<
            Result<
                neomacs_display_protocol::SelectionReply,
                neomacs_display_protocol::SelectionError,
            >,
        >,
    },
    GetExistence {
        selection: ClipboardSelection,
        expires_at: Instant,
        reply: Sender<
            Result<
                neomacs_display_protocol::SelectionExistence,
                neomacs_display_protocol::SelectionError,
            >,
        >,
    },
    GetOwnership {
        selection: ClipboardSelection,
        expires_at: Instant,
        reply: Sender<Result<SelectionOwner, neomacs_display_protocol::SelectionError>>,
    },
}

impl ClipboardCommand {
    /// The selection operation reported by transport errors for this command.
    pub fn operation(&self) -> neomacs_display_protocol::SelectionOperation {
        use neomacs_display_protocol::{SelectionOperation, SelectionRequest};
        match self {
            Self::SetSelection { .. } => SelectionOperation::Set,
            Self::ClearSelection { .. } => SelectionOperation::Clear,
            Self::GetSelection { request, .. } => match request {
                SelectionRequest::Targets => SelectionOperation::Targets,
                SelectionRequest::Timestamp | SelectionRequest::Target(_) => {
                    SelectionOperation::Get
                }
            },
            Self::GetExistence { .. } => SelectionOperation::Exists,
            Self::GetOwnership { .. } => SelectionOperation::Owner,
        }
    }

    pub(crate) fn is_expired(&self) -> bool {
        let expires_at = match self {
            Self::SetSelection { expires_at, .. }
            | Self::ClearSelection { expires_at, .. }
            | Self::GetSelection { expires_at, .. }
            | Self::GetExistence { expires_at, .. }
            | Self::GetOwnership { expires_at, .. } => expires_at,
        };
        Instant::now() >= *expires_at
    }
}

/// Command from Emacs to render thread
#[derive(Debug)]
// This public transport enum preserves its established by-value command API.
// Boxing `Config` would move the same downstream break one level outward.
#[allow(clippy::large_enum_variant)]
pub enum RenderCommand {
    Lifecycle(LifecycleCommand),
    Window(WindowCommand),
    Asset(AssetCommand),
    #[cfg(feature = "neo-term")]
    Terminal(TerminalCommand),
    Ui(UiCommand),
    Config(ConfigCommand),
    Clipboard(ClipboardCommand),
}

/// What the render thread does with a command it takes off `cmd_rx` while
/// it holds general command processing.
///
/// Two holds exist:
/// - macOS `-[NSMenuDelegate menuNeedsUpdate:]`, while it holds the AppKit
///   thread for the evaluator's deep menu-bar fill;
/// - GPU startup, while the device is acquired and the renderer's pipelines
///   compile, before any GPU-dependent command can run.
///
/// The evaluator keeps running Lisp during either (a menu item's `:enable`
/// form, the menu bar's first redisplay), so it may send commands and block
/// on their answers. A hold answers exactly the commands that need neither
/// the GPU nor the held thread's other state, and fabricates nothing: a
/// reply invented here would be an answer the evaluator never received from
/// the component it asked.
#[derive(Debug)]
pub enum HeldCommandClass {
    /// A clipboard request, served now by the clipboard service. The
    /// evaluator blocks on its reply while `gui-backend-selection-exists-p`
    /// runs.
    Serviced(ClipboardCommand),
    /// A cooperative main-thread task (e.g. a macOS AppKit/WebKit dynamic
    /// module call). It needs no GPU resources and the evaluator blocks on it.
    MainThreadTask(neomacs_display_protocol::MainThreadTask),
    /// An AppleScript request (`ns-do-applescript`). It needs no GPU resources
    /// and the evaluator blocks synchronously on its reply, so it must be
    /// serviced during cooperative holds (e.g. `menu-bar-update-hook` or
    /// nested main-thread module callbacks).
    #[cfg(target_os = "macos")]
    NsRunAppleScript {
        source: String,
        reply: crossbeam_channel::Sender<Option<neomacs_display_protocol::NsAppleScriptValue>>,
    },
    /// A service request (`ns-perform-service`). The evaluator blocks on it as
    /// on [`Self::NsRunAppleScript`].
    #[cfg(target_os = "macos")]
    NsPerformService {
        service: String,
        text: Option<String>,
        reply: crossbeam_channel::Sender<neomacs_display_protocol::NsServiceResult>,
    },
    /// A pump-wakeup sentinel for an active [`MainThreadPump`]; no-op outside a wait.
    WakePump,
    /// Held until the hold ends, payload intact. `RenderApp::process_commands`
    /// drains the held commands in arrival order before it reads new ones.
    Deferred(RenderCommand),
}

impl RenderCommand {
    /// Classify this command for a hold ([`HeldCommandClass`]). Every
    /// variant is listed, so a new command states its class here.
    pub fn classify_while_held(self) -> HeldCommandClass {
        match self {
            Self::Clipboard(cmd) => HeldCommandClass::Serviced(cmd),
            Self::Lifecycle(LifecycleCommand::RunMainThreadTask(task)) => {
                HeldCommandClass::MainThreadTask(task)
            }
            Self::Lifecycle(LifecycleCommand::WakeMainThreadPump) => HeldCommandClass::WakePump,
            Self::Lifecycle(cmd) => HeldCommandClass::Deferred(Self::Lifecycle(cmd)),
            #[cfg(target_os = "macos")]
            Self::Window(WindowCommand::NsRunAppleScript { source, reply }) => {
                HeldCommandClass::NsRunAppleScript { source, reply }
            }
            #[cfg(target_os = "macos")]
            Self::Window(WindowCommand::NsPerformService {
                service,
                text,
                reply,
            }) => HeldCommandClass::NsPerformService {
                service,
                text,
                reply,
            },
            Self::Window(cmd) => HeldCommandClass::Deferred(Self::Window(cmd)),
            Self::Asset(cmd) => HeldCommandClass::Deferred(Self::Asset(cmd)),
            #[cfg(feature = "neo-term")]
            Self::Terminal(cmd) => HeldCommandClass::Deferred(Self::Terminal(cmd)),
            Self::Ui(cmd) => HeldCommandClass::Deferred(Self::Ui(cmd)),
            Self::Config(cmd) => HeldCommandClass::Deferred(Self::Config(cmd)),
        }
    }
}

/// Channel capacities
// Frame channel: unbounded so try_send never drops frames.
// The render thread drains all queued frames and keeps only the latest
// (see poll_frame()), so memory stays bounded in practice.
//
// GNU Emacs' `kbd_buffer` holds 4096 input events and `tty_read_avail_input`
// stops reading terminal bytes when the buffer is under pressure rather than
// silently dropping command input.  Keep Neomacs' render-to-evaluator input
// queue at the same scale and use backpressure for durable user input below.
const INPUT_CHANNEL_CAPACITY: usize = 4096;
pub(crate) const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// Effective full-frame shader availability published by the render thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameShaderAvailability {
    /// No adapter has been selected. Callers may queue a request; bootstrap
    /// will negotiate the final policy before processing normal commands.
    Pending = 0,
    Available = 1,
    SuppressedByQualityPolicy = 2,
}

/// Identity of one requested full-frame shader state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameShaderRequestId(u64);

/// Renderer-acknowledged state for one frame-shader request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameShaderExecution {
    Absent,
    Pending,
    Installed,
    Rejected,
    SuppressedByQualityPolicy,
}

#[derive(Debug, Clone, Copy)]
struct FrameShaderRuntimeState {
    next_request: u64,
    current_request: FrameShaderRequestId,
    requested: bool,
    execution: FrameShaderExecution,
}

impl Default for FrameShaderRuntimeState {
    fn default() -> Self {
        Self {
            next_request: 1,
            current_request: FrameShaderRequestId(0),
            requested: false,
            execution: FrameShaderExecution::Absent,
        }
    }
}

/// Display capability and renderer-acknowledged shader state shared by both
/// thread handles.
///
/// The availability field remains lock-free for the synchronous Lisp policy
/// check. Request generations and acknowledgements use one small mutex so a
/// late renderer reply cannot describe a newer request.
#[derive(Debug)]
pub struct SharedRenderCapabilities {
    frame_shader: AtomicU8,
    frame_shader_runtime: Mutex<FrameShaderRuntimeState>,
}

impl Default for SharedRenderCapabilities {
    fn default() -> Self {
        Self::new(FrameShaderAvailability::Pending)
    }
}

/// Prepared evaluator-side request. Dropping it before [`commit`](Self::commit)
/// restores the previous logical state, so a disconnected command channel
/// cannot publish an unqueued request.
pub struct PreparedFrameShaderRequest<'a> {
    capabilities: &'a SharedRenderCapabilities,
    request: FrameShaderRequestId,
    previous: FrameShaderRuntimeState,
    committed: bool,
}

impl PreparedFrameShaderRequest<'_> {
    pub fn id(&self) -> FrameShaderRequestId {
        self.request
    }

    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PreparedFrameShaderRequest<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut state = self.capabilities.frame_shader_runtime_state();
        if state.current_request == self.request {
            let next_request = state.next_request;
            *state = self.previous;
            state.next_request = next_request;
        }
    }
}

impl SharedRenderCapabilities {
    /// Construct a fixed initial snapshot. Embedders normally use
    /// [`Default`] (pending); an explicit value is useful when constructing a
    /// host around an already-negotiated renderer.
    pub fn new(frame_shader: FrameShaderAvailability) -> Self {
        Self {
            frame_shader: AtomicU8::new(frame_shader as u8),
            frame_shader_runtime: Mutex::new(FrameShaderRuntimeState::default()),
        }
    }

    fn frame_shader_runtime_state(&self) -> std::sync::MutexGuard<'_, FrameShaderRuntimeState> {
        match self.frame_shader_runtime.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Reserve and publish a pending request before it is queued. The
    /// returned transaction rolls back unless the caller commits it.
    pub fn prepare_frame_shader_request(&self, requested: bool) -> PreparedFrameShaderRequest<'_> {
        let mut state = self.frame_shader_runtime_state();
        let previous = *state;
        let request = FrameShaderRequestId(state.next_request);
        state.next_request = state
            .next_request
            .checked_add(1)
            .expect("frame shader request id exhausted");
        state.current_request = request;
        state.requested = requested;
        state.execution = if requested {
            match self.frame_shader_availability() {
                FrameShaderAvailability::SuppressedByQualityPolicy => {
                    FrameShaderExecution::SuppressedByQualityPolicy
                }
                FrameShaderAvailability::Pending | FrameShaderAvailability::Available => {
                    FrameShaderExecution::Pending
                }
            }
        } else {
            FrameShaderExecution::Pending
        };
        drop(state);
        PreparedFrameShaderRequest {
            capabilities: self,
            request,
            previous,
            committed: false,
        }
    }

    /// Observe effective state only if REQUEST still names the latest request.
    pub fn frame_shader_execution(&self, request: FrameShaderRequestId) -> FrameShaderExecution {
        let state = self.frame_shader_runtime_state();
        if state.current_request == request {
            state.execution
        } else {
            FrameShaderExecution::Rejected
        }
    }

    pub(crate) fn acknowledge_frame_shader(
        &self,
        request: FrameShaderRequestId,
        execution: FrameShaderExecution,
    ) -> bool {
        let mut state = self.frame_shader_runtime_state();
        if state.current_request == request {
            state.execution = execution;
            true
        } else {
            false
        }
    }

    pub fn frame_shader_availability(&self) -> FrameShaderAvailability {
        match self.frame_shader.load(Ordering::Acquire) {
            1 => FrameShaderAvailability::Available,
            2 => FrameShaderAvailability::SuppressedByQualityPolicy,
            _ => FrameShaderAvailability::Pending,
        }
    }

    pub(crate) fn publish_frame_shader_availability(&self, availability: FrameShaderAvailability) {
        self.frame_shader
            .store(availability as u8, Ordering::Release);
        let mut state = self.frame_shader_runtime_state();
        if state.requested {
            state.execution = match availability {
                FrameShaderAvailability::SuppressedByQualityPolicy => {
                    FrameShaderExecution::SuppressedByQualityPolicy
                }
                FrameShaderAvailability::Pending | FrameShaderAvailability::Available => {
                    if state.execution == FrameShaderExecution::SuppressedByQualityPolicy {
                        FrameShaderExecution::Pending
                    } else {
                        state.execution
                    }
                }
            };
        }
    }

    /// Invalidate renderer-owned acknowledgement before device teardown while
    /// preserving the evaluator's declarative request for recovery replay.
    pub(crate) fn begin_renderer_reset(&self) {
        let mut state = self.frame_shader_runtime_state();
        state.execution = if state.requested {
            FrameShaderExecution::Pending
        } else {
            FrameShaderExecution::Absent
        };
    }
}

/// Native X11 window ids for one Emacs GUI frame.
///
/// `window_id` is the frame's own X window (GNU's `window-id`); for a winit
/// top-level with no window manager yet, `outer_window_id` is the same XID and
/// answers GNU's `outer-window-id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeWindowIds {
    pub window_id: u64,
    pub outer_window_id: u64,
}

/// Emacs frame id -> native X11 window ids.  Written by the render thread when
/// an OS window is realized; read by the evaluator to answer the `window-id`
/// and `outer-window-id` frame parameters.  `0` holds the adopted primary
/// window until it learns its Emacs frame id.
pub type SharedNativeWindowIds = Arc<Mutex<HashMap<u64, NativeWindowIds>>>;

/// Move the ids recorded under the pending primary id (0) to the real frame id.
pub fn rekey_native_window_ids(ids: &SharedNativeWindowIds, from: u64, to: u64) {
    if let Ok(mut map) = ids.lock()
        && let Some(ids) = map.remove(&from)
    {
        map.insert(to, ids);
    }
}

/// Forget the window ids of a destroyed frame.
pub fn remove_native_window_ids(ids: &SharedNativeWindowIds, frame_id: u64) {
    if let Ok(mut map) = ids.lock() {
        map.remove(&frame_id);
    }
}

/// Communication channels between threads
pub struct ThreadComms {
    /// Frame display state: Emacs → Render
    pub frame_tx: FrameSender,
    pub frame_rx: FrameReceiver,

    /// Commands: Emacs → Render
    pub cmd_tx: RenderCommandSender,
    pub cmd_rx: Receiver<RenderCommand>,

    /// Input events: Render → Emacs
    pub input_tx: Sender<InputEvent>,
    pub input_rx: Receiver<InputEvent>,

    pub capabilities: Arc<SharedRenderCapabilities>,
    pub tooltip_context: Arc<neomacs_display_protocol::tooltip::TooltipContext>,
    pub frame_opacity: Arc<Mutex<FrameOpacityState>>,
    pub native_window_ids: SharedNativeWindowIds,
    pub frame_monitors: neomacs_display_protocol::monitor::FrameMonitors,
    /// Latest complete auxiliary snapshot per logical frame. An occupied
    /// slot has exactly one queued PublishScrollCoverage wake.
    pub auxiliary_scroll_coverage: Arc<
        Mutex<
            std::collections::HashMap<
                neomacs_display_protocol::DisplayFrameId,
                neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
            >,
        >,
    >,
    image_decoder: Option<neomacs_renderer_wgpu::ImageDecoder>,
}

impl ThreadComms {
    /// Create new thread communication channels
    pub fn new() -> Self {
        let (frame_tx, frame_rx) = frame_mailbox::channel();
        let (cmd_tx, cmd_rx) = RenderCommandSender::default_channel();
        let (input_tx, input_rx) = bounded(INPUT_CHANNEL_CAPACITY);
        let capabilities = Arc::new(SharedRenderCapabilities::default());
        Self {
            frame_tx,
            frame_rx,
            cmd_tx,
            cmd_rx,
            input_tx,
            input_rx,
            capabilities,
            tooltip_context: Arc::default(),
            frame_opacity: Arc::default(),
            native_window_ids: Arc::default(),
            frame_monitors: Default::default(),
            auxiliary_scroll_coverage: Arc::default(),
            image_decoder: None,
        }
    }

    /// Transfer the GUI's CPU image decoder to the native thread.
    /// Metadata clients can submit work before GPU resources exist.
    pub fn with_image_decoder(mut self, decoder: neomacs_renderer_wgpu::ImageDecoder) -> Self {
        self.image_decoder = Some(decoder);
        self
    }

    /// Split into Emacs-side and Render-side handles
    pub fn split(self) -> (EmacsComms, RenderComms) {
        let emacs = EmacsComms {
            tooltip_context: self.tooltip_context.clone(),
            frame_opacity: Arc::clone(&self.frame_opacity),
            auxiliary_scroll_coverage: Arc::clone(&self.auxiliary_scroll_coverage),
            frame_tx: self.frame_tx,
            cmd_tx: self.cmd_tx,
            input_rx: self.input_rx,
            capabilities: Arc::clone(&self.capabilities),
            native_window_ids: Arc::clone(&self.native_window_ids),
            frame_monitors: self.frame_monitors.clone(),
        };

        let render = RenderComms {
            input_stream: Default::default(),
            image_decoder: self.image_decoder,
            tooltip_context: self.tooltip_context,
            frame_opacity: self.frame_opacity,
            auxiliary_scroll_coverage: self.auxiliary_scroll_coverage,
            frame_rx: self.frame_rx,
            cmd_rx: self.cmd_rx,
            input_tx: self.input_tx,
            capabilities: self.capabilities,
            native_window_ids: self.native_window_ids,
            frame_monitors: self.frame_monitors,
        };

        (emacs, render)
    }
}

impl Default for ThreadComms {
    fn default() -> Self {
        Self::new()
    }
}

/// Emacs thread communication handle
pub struct EmacsComms {
    pub frame_tx: FrameSender,
    pub cmd_tx: RenderCommandSender,
    pub input_rx: Receiver<InputEvent>,
    pub capabilities: Arc<SharedRenderCapabilities>,
    pub tooltip_context: Arc<neomacs_display_protocol::tooltip::TooltipContext>,
    pub frame_opacity: Arc<Mutex<FrameOpacityState>>,
    pub native_window_ids: SharedNativeWindowIds,
    pub frame_monitors: neomacs_display_protocol::monitor::FrameMonitors,
    /// Latest complete auxiliary snapshot per logical frame. An occupied
    /// slot has exactly one queued PublishScrollCoverage wake.
    pub auxiliary_scroll_coverage: Arc<
        Mutex<
            std::collections::HashMap<
                neomacs_display_protocol::DisplayFrameId,
                neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
            >,
        >,
    >,
}

/// Render thread communication handle
pub struct RenderComms {
    pub(crate) image_decoder: Option<neomacs_renderer_wgpu::ImageDecoder>,
    input_stream: neomacs_display_protocol::input_progress::InputStream,
    pub frame_rx: FrameReceiver,
    pub cmd_rx: Receiver<RenderCommand>,
    pub input_tx: Sender<InputEvent>,
    pub capabilities: Arc<SharedRenderCapabilities>,
    pub tooltip_context: Arc<neomacs_display_protocol::tooltip::TooltipContext>,
    pub frame_opacity: Arc<Mutex<FrameOpacityState>>,
    pub native_window_ids: SharedNativeWindowIds,
    pub frame_monitors: neomacs_display_protocol::monitor::FrameMonitors,
    /// Latest complete auxiliary snapshot per logical frame. An occupied
    /// slot has exactly one queued PublishScrollCoverage wake.
    pub auxiliary_scroll_coverage: Arc<
        Mutex<
            std::collections::HashMap<
                neomacs_display_protocol::DisplayFrameId,
                neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage,
            >,
        >,
    >,
}

impl RenderComms {
    /// Remove under the slot lock; callers apply after this guard is released.
    pub fn take_scroll_coverage(
        &self,
        frame: neomacs_display_protocol::DisplayFrameId,
    ) -> Option<neomacs_display_protocol::scroll_coverage::AuxiliaryScrollCoverage> {
        self.auxiliary_scroll_coverage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&frame)
    }

    fn observe_scroll_input(event: InputEvent) -> InputEvent {
        #[cfg(target_os = "linux")]
        if neomacs_display_protocol::input_latency::enabled() {
            let target = match &event {
                InputEvent::Key {
                    key: neovm_core::keyboard::FrontendKey::Keysym(0xff55 | 0xff56),
                    pressed: true,
                    emacs_frame_id,
                    ..
                } => Some((*emacs_frame_id, "page")),
                InputEvent::PositionedPointer(PositionedPointerInput {
                    position,
                    action: PointerAction::Scroll { delta, .. },
                    ..
                }) => Some((
                    position.target_frame_id,
                    match delta {
                        ScrollDelta::Lines { .. } => "wheel",
                        ScrollDelta::Pixels { .. } => "precise",
                    },
                )),
                _ => None,
            };
            if let Some((frame, kind)) = target {
                let mut time = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                // SAFETY: valid out-pointer, POSIX monotonic clock. The
                // compositor's clock ID must match before subtraction.
                if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0 {
                    let time = neomacs_display_protocol::input_latency::PlatformTimestamp {
                        clock_id: libc::CLOCK_MONOTONIC as u32,
                        nanoseconds: time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64,
                    };
                    if let Some(token) =
                        neomacs_display_protocol::input_latency::received(frame, kind, time)
                    {
                        return InputEvent::Observed {
                            token,
                            event: Box::new(event),
                        };
                    }
                }
            }
        }
        event
    }

    fn is_lossy_input_event(event: &InputEvent) -> bool {
        matches!(
            event,
            InputEvent::PositionedPointer(PositionedPointerInput {
                action: PointerAction::Move { .. },
                ..
            })
        ) || matches!(
            event,
            // A drag sends the place of the thumb again with the next motion.
            InputEvent::ScrollBar {
                event: neomacs_display_protocol::ScrollBarEvent {
                    action: neomacs_display_protocol::ScrollBarAction::MoveThumb,
                    ..
                },
                ..
            }
        ) || matches!(
            event,
            InputEvent::WebView(neomacs_webview::WebViewEvent::LoadProgressChanged { .. })
        )
    }

    fn should_log_delivery(event: &InputEvent) -> bool {
        matches!(
            event,
            InputEvent::WindowResize { .. }
                | InputEvent::WindowResizeRequestCompleted { .. }
                | InputEvent::WindowMoved { .. }
                | InputEvent::WindowFullscreenChanged { .. }
                | InputEvent::WindowIconifyChanged { .. }
                | InputEvent::WindowFrameInsetsChanged { .. }
                | InputEvent::WindowClose { .. }
                | InputEvent::DisplayDisconnected
                | InputEvent::ApplicationQuit { .. }
                | InputEvent::ApplicationShowPreferences { .. }
                | InputEvent::WindowFocus { .. }
                | InputEvent::MonitorsChanged { .. }
                | InputEvent::NativeMenuBarSelection { .. }
                | InputEvent::NativeMenuBarRefreshRequest { .. }
                | InputEvent::SelectionLost { .. }
                | InputEvent::SelectionRefreshRequest { .. }
                | InputEvent::NativeMenuBarItemsDiscarded { .. }
                | InputEvent::NativeToolBarSelection { .. }
                | InputEvent::NativeToolBarToggle { .. }
                | InputEvent::DisplayReset
        )
    }

    fn event_name(event: &InputEvent) -> &'static str {
        match event {
            InputEvent::Observed { event, .. } | InputEvent::Tracked { event, .. } => {
                Self::event_name(event)
            }
            InputEvent::RawTtyBytes { .. } => "raw-tty-bytes",
            InputEvent::Key { .. } => "key",
            InputEvent::ApplicationQuit { .. } => "application-quit",
            InputEvent::ApplicationShowPreferences { .. } => "application-show-preferences",
            InputEvent::ApplicationOpenFile { .. } => "application-open-file",
            InputEvent::PositionedPointer(PositionedPointerInput { action, .. }) => match action {
                PointerAction::Button { .. } => "positioned-pointer-button",
                PointerAction::Move { .. } => "positioned-pointer-move",
                PointerAction::Scroll { .. } => "positioned-pointer-scroll",
                PointerAction::Pinch { .. } => "positioned-pointer-pinch",
                PointerAction::TouchEnd => "positioned-pointer-touch-end",
            },
            InputEvent::ScrollBar { .. } => "scroll-bar",
            InputEvent::WindowResize { .. } => "window-resize",
            InputEvent::WindowResizeRequestCompleted { .. } => "window-resize-request-completed",
            InputEvent::WindowMoved { .. } => "window-moved",
            InputEvent::WindowFullscreenChanged { .. } => "window-fullscreen-changed",
            InputEvent::WindowIconifyChanged { .. } => "window-iconify-changed",
            InputEvent::WindowFrameInsetsChanged { .. } => "window-frame-insets-changed",
            InputEvent::WindowClose { .. } => "window-close",
            InputEvent::ImePreedit { .. } => "ime-preedit",
            InputEvent::DisplayDisconnected => "display-disconnected",
            InputEvent::WindowFocus { .. } => "window-focus",
            InputEvent::MonitorsChanged { .. } => "monitors-changed",
            InputEvent::DisplayReset => "display-reset",
            InputEvent::WebView(event) => match event {
                neomacs_webview::WebViewEvent::Ready { .. } => "webview-ready",
                neomacs_webview::WebViewEvent::Failed { .. } => "webview-failed",
                neomacs_webview::WebViewEvent::FrameDropped { .. } => "webview-frame-dropped",
                neomacs_webview::WebViewEvent::Closed { .. } => "webview-closed",
                neomacs_webview::WebViewEvent::TitleChanged { .. } => "webview-title-changed",
                neomacs_webview::WebViewEvent::UriChanged { .. } => "webview-uri-changed",
                neomacs_webview::WebViewEvent::LoadProgressChanged { .. } => {
                    "webview-load-progress-changed"
                }
                neomacs_webview::WebViewEvent::LoadChanged { .. } => "webview-load-changed",
                neomacs_webview::WebViewEvent::LoadFinished { .. } => "webview-load-finished",
                neomacs_webview::WebViewEvent::DownloadRequested { .. } => {
                    "webview-download-requested"
                }
                neomacs_webview::WebViewEvent::ScriptFinished { .. } => "webview-script-finished",
                neomacs_webview::WebViewEvent::ProcessFailed { .. } => "webview-process-failed",
                neomacs_webview::WebViewEvent::FocusChanged { .. } => "webview-focus-changed",
                neomacs_webview::WebViewEvent::HistoryChanged { .. } => "webview-history-changed",
            },
            InputEvent::ImageStateChanged { .. } => "image-state-changed",
            InputEvent::SurfaceCreateFailed { .. } => "surface-create-failed",
            InputEvent::FrameShaderFailed { .. } => "frame-shader-failed",
            InputEvent::VideoFailed { .. } => "video-failed",
            InputEvent::MenuSelection { .. } => "menu-selection",
            InputEvent::FileDrop { .. } => "file-drop",
            InputEvent::TextDrop { .. } => "text-drop",
            InputEvent::ToolBarClick { .. } => "toolbar-click",
            InputEvent::PresentedPointer { .. } => "presented-pointer",
            InputEvent::PresentationActivated { .. } => "presentation-activated",
            InputEvent::PresentationDiscarded { .. } => "presentation-discarded",
            InputEvent::PresentationRetired { .. } => "presentation-retired",
            InputEvent::MenuBarClick { .. } => "menubar-click",
            InputEvent::NativeMenuBarSelection { .. } => "native-menubar-selection",
            InputEvent::NativeMenuBarRefreshRequest { .. } => "native-menubar-refresh-request",
            InputEvent::SelectionLost { .. } => "selection-lost",
            InputEvent::SelectionRefreshRequest { .. } => "selection-refresh-request",
            InputEvent::NativeMenuBarItemsDiscarded { .. } => "native-menubar-items-discarded",
            InputEvent::NativeToolBarSelection { .. } => "native-toolbar-selection",
            InputEvent::NativeToolBarToggle { .. } => "native-toolbar-toggle",
            #[cfg(feature = "neo-term")]
            InputEvent::TerminalCreateFailed { .. } => "terminal-create-failed",
            #[cfg(feature = "neo-term")]
            InputEvent::TerminalExited { .. } => "terminal-exited",
            #[cfg(feature = "neo-term")]
            InputEvent::TerminalTitleChanged { .. } => "terminal-title-changed",
        }
    }

    /// Queue a display input event for the input bridge.
    ///
    /// After converting the display event, the bridge owns notifying the
    /// evaluator's wait backend.
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.send_input_with_receipt(event);
    }

    pub fn send_input_with_receipt(
        &self,
        event: InputEvent,
    ) -> (
        Option<neomacs_display_protocol::input_progress::InputReceipt>,
        Option<neomacs_display_protocol::input_latency::InputToken>,
    ) {
        let receipt = if matches!(
            &event,
            InputEvent::Key {
                key: neovm_core::keyboard::FrontendKey::Keysym(0xff55 | 0xff56),
                pressed: true,
                ..
            } | InputEvent::PositionedPointer(PositionedPointerInput {
                action: PointerAction::Scroll { .. },
                ..
            })
        ) {
            self.input_stream.issue()
        } else {
            None
        };
        let observer = receipt.as_ref().map(|delivery| delivery.receipt());
        let event = Self::observe_scroll_input(event);
        let token = match &event {
            InputEvent::Observed { token, .. } => Some(*token),
            _ => None,
        };
        let event = if let Some(receipt) = receipt {
            InputEvent::Tracked {
                receipt,
                event: Box::new(event),
            }
        } else {
            event
        };
        let log_delivery = Self::should_log_delivery(&event);
        let event_name = Self::event_name(&event);
        if Self::is_lossy_input_event(&event) {
            match self.input_tx.try_send(event) {
                Ok(()) => {
                    if log_delivery {
                        tracing::debug!("send_input: queued {}", event_name);
                    }
                }
                Err(TrySendError::Full(event)) => {
                    tracing::debug!(
                        "send_input: dropped lossy {} because the input queue is full",
                        Self::event_name(&event)
                    );
                }
                Err(TrySendError::Disconnected(event)) => {
                    tracing::warn!(
                        "send_input: dropped {} because the input queue is disconnected",
                        Self::event_name(&event)
                    );
                }
            }
            return (observer, token);
        }

        match self.input_tx.send(event) {
            Ok(()) => {
                if log_delivery {
                    tracing::debug!("send_input: queued {}", event_name);
                }
            }
            Err(err) => {
                tracing::warn!(
                    "send_input: dropped {} because the input queue is disconnected",
                    Self::event_name(&err.0)
                );
            }
        }
        (observer, token)
    }
}

#[cfg(test)]
#[path = "thread_comm/tests/thread_comm_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/positioned_input_test.rs"]
mod positioned_input_test;

#[cfg(test)]
#[path = "thread_comm/tests/auxiliary_scroll_coverage_test.rs"]
mod auxiliary_scroll_coverage_tests;
