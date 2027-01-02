//! GNU-style DEFSYM table: fixed spellings with fixed `SymId`s.
//!
//! GNU holds every well-known symbol as a static `Lisp_Object` (`Qfoo`),
//! created once at startup and never looked up again. This table is the
//! Neo equivalent: `SymbolRegistry::new` seeds every spelling below, in
//! declaration order, immediately after the nil/t/unbound seeds, and asserts
//! the assigned id equals [`WellKnown::id`]. A use site is therefore a
//! constant id read: no registry lock, no name hash, no epoch check.
//!
//! The table is one list: the enum variants and [`NAMES`] are expanded from
//! the same macro invocation, so order and spellings cannot drift. The
//! compile-time checks below reject duplicate spellings, keyword spellings
//! outside the explicit GNU DEFSYM/bootstrap-literal lists, and the three constructor seeds. Face
//! keywords (`:family`, `:ignore-defface`, and the rest of the `xfaces.c`
//! `DEFSYM`s), coding-property/bootstrap-literal keywords, and image-property
//! keywords are appended to the table. Earlier ids stay put.
//! `SEED_SYMBOL_COUNT` grows by that suffix only.
//!
//! After `(unintern "foo")` the constant still names the original symbol (as
//! in GNU); the registry merely stops mapping the spelling to it, and Lisp
//! interning the spelling again allocates a new symbol.

use super::SymId;

/// First `SymId` assigned to a table spelling; nil/t/unbound occupy 0..3.
pub const FIRST_ID: u32 = 3;

macro_rules! well_known_table {
    ($($variant:ident = $spelling:literal),* $(,)?) => {
        /// A fixed GNU spelling with a compile-time `SymId`.
        #[repr(u32)]
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumCount, strum::VariantArray,
        )]
        pub enum WellKnown {
            $($variant),*
        }

        /// Every spelling, in variant order.
        pub const NAMES: &[&str] = &[$($spelling),*];

        impl WellKnown {
            /// Total table entries.
            pub const COUNT: usize = <Self as strum::EnumCount>::COUNT;

            /// Every variant in declaration order.
            pub const VARIANTS: &'static [Self] = <Self as strum::VariantArray>::VARIANTS;

            /// The process-lifetime identity seeded at registry construction.
            #[inline]
            pub const fn id(self) -> SymId {
                SymId(FIRST_ID + self as u32)
            }

            /// The spelling this identity was seeded from.
            #[inline]
            pub const fn name(self) -> &'static str {
                NAMES[self as usize]
            }

            /// Whether `id` is one of the constructor-seeded table
            /// identities. GNU's initial obarray always contains every
            /// DEFSYM, so source-surface cleanup must never unintern one.
            #[inline]
            pub const fn is_table_id(id: SymId) -> bool {
                id.0 >= FIRST_ID && id.0 - FIRST_ID < Self::COUNT as u32
            }
        }

        const _: () = {
            assert!(WellKnown::COUNT == NAMES.len());
            assert!(WellKnown::COUNT <= (u32::MAX - FIRST_ID) as usize);
            assert!(names_are_unique(NAMES));
            assert!(names_are_unique(FACE_DEFSYM_KEYWORDS));
            assert!(names_are_unique(CODING_DEFSYM_KEYWORDS));
            assert!(names_are_unique(BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS));
            assert!(names_are_unique(IMAGE_DEFSYM_KEYWORDS));
            assert!(names_are_unique(HASH_TABLE_DEFSYM_KEYWORDS));
            assert!(keyword_groups_are_disjoint(
                CODING_DEFSYM_KEYWORDS,
                BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS,
            ));
            assert!(names_exclude_seeds_and_keywords(NAMES));
            assert!(keyword_groups_are_disjoint(IMAGE_DEFSYM_KEYWORDS, CODING_DEFSYM_KEYWORDS));
            assert!(keyword_groups_are_disjoint(IMAGE_DEFSYM_KEYWORDS, BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS));
            assert!(keyword_groups_are_disjoint(HASH_TABLE_DEFSYM_KEYWORDS, FACE_DEFSYM_KEYWORDS));
            assert!(keyword_groups_are_disjoint(HASH_TABLE_DEFSYM_KEYWORDS, CODING_DEFSYM_KEYWORDS));
            assert!(keyword_groups_are_disjoint(HASH_TABLE_DEFSYM_KEYWORDS, BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS));
            assert!(keyword_groups_are_disjoint(HASH_TABLE_DEFSYM_KEYWORDS, IMAGE_DEFSYM_KEYWORDS));
            assert!(keyword_group_is_seeded(NAMES, FACE_DEFSYM_KEYWORDS));
            assert!(keyword_group_is_seeded(NAMES, CODING_DEFSYM_KEYWORDS));
            assert!(keyword_group_is_seeded(NAMES, BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS));
            assert!(keyword_group_is_seeded(NAMES, IMAGE_DEFSYM_KEYWORDS));
            assert!(keyword_group_is_seeded(NAMES, HASH_TABLE_DEFSYM_KEYWORDS));
        };
    };
}

/// Byte equality usable in const evaluation.
const fn str_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

const fn names_are_unique(names: &[&str]) -> bool {
    let mut left = 0;
    while left < names.len() {
        let mut right = left + 1;
        while right < names.len() {
            if str_eq(names[left], names[right]) {
                return false;
            }
            right += 1;
        }
        left += 1;
    }
    true
}

/// Keyword spellings GNU keeps as `DEFSYM` statics in `src/xfaces.c:7463-7523`.
/// These face sentinels retain identity after `unintern`, as does
/// `Qunspecified`. Only explicitly cited DEFSYM keyword lists are admitted.
const FACE_DEFSYM_KEYWORDS: &[&str] = &[
    ":ignore-defface",
    ":bold",
    ":italic",
    ":position",
    ":color",
    ":style",
    ":line-width",
    ":family",
    ":foundry",
    ":width",
    ":height",
    ":weight",
    ":slant",
    ":underline",
    ":inverse-video",
    ":foreground",
    ":background",
    ":stipple",
    ":overline",
    ":strike-through",
    ":box",
    ":font",
    ":inherit",
    ":fontset",
    ":distant-foreground",
    ":extend",
];

/// Coding-property statics used by the public plist prefix and
/// `Fcoding_system_put`'s EQ dispatch (coding.c:11444-11451,11531-11572),
/// declared at coding.c:11835-11842 and process.c:8873 (`QCname`) in GNU
/// a360712c9d272d950d8d8255ef74570f7e90b7d9. A keyword namesake created
/// after uninterning is an ordinary plist key, not the original QC object.
const CODING_DEFSYM_KEYWORDS: &[&str] = &[
    ":mnemonic",
    ":default-char",
    ":ascii-compatible-p",
    ":decode-translation-table",
    ":encode-translation-table",
    ":post-read-conversion",
    ":pre-write-conversion",
    ":category",
    ":name",
];

/// Native plist recipes retain these startup keyword objects until their
/// owner first materializes the public list. These are NOT DEFSYM statics:
/// five are explicit C startup interns (coding.c:12246,12252,12254,12261,12272),
/// and :mime-charset is a preloaded Lisp literal (mule-conf.el:1368, loaded
/// unconditionally by loadup.el:134), at GNU a360712c9d272d950d8d8255ef74570f7e90b7d9.
/// This separate finite list permits no arbitrary keyword identities.
const BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS: &[&str] = &[
    ":coding-type",
    ":for-unibyte",
    ":docstring",
    ":eol-type",
    ":charset-list",
    ":mime-charset",
];

/// GNU image property DEFSYMs; shared face spellings occur only once in NAMES.
const IMAGE_DEFSYM_KEYWORDS: &[&str] = &[
    ":type",
    ":file",
    ":data",
    ":width",
    ":max-width",
    ":height",
    ":max-height",
    ":scale",
    ":foreground",
    ":background",
    ":ascent",
    ":margin",
    ":relief",
    ":conversion",
    ":color-symbols",
    ":heuristic-mask",
    ":index",
    ":crop",
    ":rotation",
    ":matrix",
    ":transform-smoothing",
    ":color-adjustment",
    ":mask",
    ":flip",
    ":loader",
    ":pt-width",
    ":pt-height",
    ":base-uri",
    ":css",
    ":animate-buffer",
    ":animate-tardiness",
    ":animate-position",
    ":format",
];

const fn keyword_groups_are_disjoint(left: &[&str], right: &[&str]) -> bool {
    let mut index = 0;
    while index < left.len() {
        if keyword_list_contains(right, left[index]) {
            return false;
        }
        index += 1;
    }
    true
}

/// Keyword spellings GNU keeps as `DEFSYM` statics in `src/fns.c:6741-6746`.
const HASH_TABLE_DEFSYM_KEYWORDS: &[&str] = &[
    ":test",
    ":size",
    ":purecopy",
    ":rehash-size",
    ":rehash-threshold",
    ":weakness",
];

const fn keyword_list_contains(keywords: &[&str], name: &str) -> bool {
    let mut index = 0;
    while index < keywords.len() {
        if str_eq(name, keywords[index]) {
            return true;
        }
        index += 1;
    }
    false
}

const fn keyword_group_is_seeded(names: &[&str], keywords: &[&str]) -> bool {
    let mut index = 0;
    while index < keywords.len() {
        if !keyword_list_contains(names, keywords[index]) {
            return false;
        }
        index += 1;
    }
    true
}

const fn names_exclude_seeds_and_keywords(names: &[&str]) -> bool {
    let mut index = 0;
    while index < names.len() {
        let name = names[index];
        if str_eq(name, "nil") || str_eq(name, "t") || str_eq(name, "unbound") {
            return false;
        }
        let bytes = name.as_bytes();
        if !bytes.is_empty()
            && bytes[0] == b':'
            && !keyword_list_contains(FACE_DEFSYM_KEYWORDS, name)
            && !keyword_list_contains(CODING_DEFSYM_KEYWORDS, name)
            && !keyword_list_contains(BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS, name)
            && !keyword_list_contains(IMAGE_DEFSYM_KEYWORDS, name)
            && !keyword_list_contains(HASH_TABLE_DEFSYM_KEYWORDS, name)
        {
            return false;
        }
        index += 1;
    }
    true
}

well_known_table! {
    AbbrevMode = "abbrev-mode",
    Alpha = "alpha",
    AlphaBackground = "alpha-background",
    AutoHscrollMode = "auto-hscroll-mode",
    AutoLower = "auto-lower",
    AutoRaise = "auto-raise",
    AutoSaveHook = "auto-save-hook",
    AutoSaveInterval = "auto-save-interval",
    AutoSaveTimeout = "auto-save-timeout",
    BackdropBlur = "backdrop-blur",
    BackdropBlurRadius = "backdrop-blur-radius",
    BackgroundColor = "background-color",
    Bar = "bar",
    BarfIfBufferReadOnly = "barf-if-buffer-read-only",
    BorderColor = "border-color",
    BorderWidth = "border-width",
    BordersRespectAlphaBackground = "borders-respect-alpha-background",
    BottomDividerWidth = "bottom-divider-width",
    BufferFileCodingSystem = "buffer-file-coding-system",
    BufferPosition = "buffer-position",
    Category = "category",
    CharScriptTable = "char-script-table",
    Charset = "charset",
    ChildFrameBorder = "child-frame-border",
    ChildFrameBorderWidth = "child-frame-border-width",
    ClearMessageFunction = "clear-message-function",
    CommandExecute = "command-execute",
    CommandRemapping = "command-remapping",
    Composition = "composition",
    CompositionFunctionTable = "composition-function-table",
    CurrentPrefixArg = "current-prefix-arg",
    Cursor = "cursor",
    CursorColor = "cursor-color",
    CursorType = "cursor-type",
    DeactivateMark = "deactivate-mark",
    DebugOnEvent = "debug-on-event",
    Default = "default",
    DefaultDirectory = "default-directory",
    DelayedWarningsHook = "delayed-warnings-hook",
    DelayedWarningsList = "delayed-warnings-list",
    DisablePointAdjustment = "disable-point-adjustment",
    Display = "display",
    DoAutoSave = "do-auto-save",
    EchoKeystrokes = "echo-keystrokes",
    EchoKeystrokesHelp = "echo-keystrokes-help",
    EldocLastMessage = "eldoc-last-message",
    EscapeGlyph = "escape-glyph",
    Eval = "eval",
    ExecutingKbdMacro = "executing-kbd-macro",
    Exit = "exit",
    ExpandAbbrev = "expand-abbrev",
    Explicit = "explicit",
    Face = "face",
    FaceAlias = "face-alias",
    FillColumnIndicator = "fill-column-indicator",
    Font = "font",
    FontBackend = "font-backend",
    FontLockFace = "font-lock-face",
    FontParameter = "font-parameter",
    FontificationFunctions = "fontification-functions",
    Fontified = "fontified",
    Fontsize = "fontsize",
    ForegroundColor = "foreground-color",
    FrameAlphaLowerLimit = "frame-alpha-lower-limit",
    Fringe = "fringe",
    FringeIndicatorAlist = "fringe-indicator-alist",
    Fullscreen = "fullscreen",
    FuncallInteractively = "funcall-interactively",
    GlobalDisablePointAdjustment = "global-disable-point-adjustment",
    GlyphlessChar = "glyphless-char",
    HeaderLine = "header-line",
    Height = "height",
    HelpChar = "help-char",
    HelpEcho = "help-echo",
    HelpEventList = "help-event-list",
    HorizontalScrollBars = "horizontal-scroll-bars",
    HscrollMargin = "hscroll-margin",
    HscrollStep = "hscroll-step",
    IconName = "icon-name",
    IconType = "icon-type",
    Identity = "identity",
    ImageScalingFactor = "image-scaling-factor",
    InhibitDebugger = "inhibit-debugger",
    InhibitDoubleBuffering = "inhibit-double-buffering",
    InhibitEolConversion = "inhibit-eol-conversion",
    InhibitMessage = "inhibit-message",
    InhibitQuit = "inhibit-quit",
    InhibitRedisplay = "inhibit-redisplay",
    InhibitEvalDuringRedisplay = "inhibit-eval-during-redisplay",
    InputDecodeMap = "input-decode-map",
    InputMethodFunction = "input-method-function",
    InputPendingPFilterEvents = "input-pending-p-filter-events",
    Interactive = "interactive",
    InternalBorderWidth = "internal-border-width",
    InternalTimerStartIdle = "internal-timer-start-idle",
    Invisible = "invisible",
    IsearchMode = "isearch-mode",
    KeyTranslationMap = "key-translation-map",
    KeyboardTranslateTable = "keyboard-translate-table",
    Keymap = "keymap",
    Lambda = "lambda",
    LastCommand = "last-command",
    LastCommandEvent = "last-command-event",
    LastEventFrame = "last-event-frame",
    LastInputEvent = "last-input-event",
    LastKbdMacro = "last-kbd-macro",
    LastNonmenuEvent = "last-nonmenu-event",
    LastPrefixArg = "last-prefix-arg",
    LastRepeatableCommand = "last-repeatable-command",
    LeftFringe = "left-fringe",
    LineHeight = "line-height",
    LinePrefix = "line-prefix",
    LineSpacing = "line-spacing",
    List = "list",
    LocalFunctionKeyMap = "local-function-key-map",
    LocalMap = "local-map",
    Macro = "macro",
    Many = "many",
    MaxImageSize = "max-image-size",
    MaxMiniWindowHeight = "max-mini-window-height",
    MemoryFull = "memory-full",
    Menu = "menu",
    MenuBarLines = "menu-bar-lines",
    MessageLogMax = "message-log-max",
    MessagesBufferName = "messages-buffer-name",
    MinHeight = "min-height",
    MinWidth = "min-width",
    ModeLine = "mode-line",
    ModeLineInNonSelectedWindows = "mode-line-in-non-selected-windows",
    ModeName = "mode-name",
    MouseColor = "mouse-color",
    MouseFace = "mouse-face",
    MouseWheelClickEvent = "mouse-wheel-click-event",
    Name = "name",
    NeomacsScrollDefinition = "neomacs--scroll-definition",
    NeomacsStartupLastCall = "neomacs--startup-last-call",
    NeomacsStartupLastPhase = "neomacs--startup-last-phase",
    NeomacsCompositorScrolling = "neomacs-compositor-scrolling",
    NeomacsCursorEffect = "neomacs-cursor-effect",
    NeovmFrameTextLines = "neovm--frame-text-lines",
    NeovmFrameTotalCols = "neovm--frame-total-cols",
    NeovmFrameTotalLines = "neovm--frame-total-lines",
    NeovmObarrayObject = "neovm--obarray-object",
    NoAcceptFocus = "no-accept-focus",
    NoFocusOnMap = "no-focus-on-map",
    NoSelfInsert = "no-self-insert",
    NoSpecialGlyphs = "no-special-glyphs",
    NobreakCharAsciiDisplay = "nobreak-char-ascii-display",
    NobreakSpace = "nobreak-space",
    NsAppearance = "ns-appearance",
    NsTransparentTitlebar = "ns-transparent-titlebar",
    Obarray = "obarray",
    Object = "object",
    Only = "only",
    OverlayArrow = "overlay-arrow",
    OverlayArrowBitmap = "overlay-arrow-bitmap",
    OverlayArrowString = "overlay-arrow-string",
    OverlayArrowVariableList = "overlay-arrow-variable-list",
    OverrideRedirect = "override-redirect",
    OverridingLocalMap = "overriding-local-map",
    OverridingTerminalLocalMap = "overriding-terminal-local-map",
    OverwriteMode = "overwrite-mode",
    OverwriteModeBinary = "overwrite-mode-binary",
    ParentFrame = "parent-frame",
    PixelScrollPrecision = "pixel-scroll-precision",
    PixelScrollPrecisionInterpolate = "pixel-scroll-precision-interpolate",
    PixelScrollPrecisionLargeScrollHeight = "pixel-scroll-precision-large-scroll-height",
    PixelScrollPrecisionMode = "pixel-scroll-precision-mode",
    PixelScrollPrecisionScrollDown = "pixel-scroll-precision-scroll-down",
    PixelScrollPrecisionScrollDownPage = "pixel-scroll-precision-scroll-down-page",
    PixelScrollPrecisionScrollUp = "pixel-scroll-precision-scroll-up",
    PixelScrollPrecisionScrollUpPage = "pixel-scroll-precision-scroll-up-page",
    PixelScrollPrecisionUseMomentum = "pixel-scroll-precision-use-momentum",
    PosVisibleInWindowP = "pos-visible-in-window-p",
    Position = "position",
    PosnAtPoint = "posn-at-point",
    PosnAtXY = "posn-at-x-y",
    PostCommandHook = "post-command-hook",
    PreCommandHook = "pre-command-hook",
    PreRedisplayFunction = "pre-redisplay-function",
    PrefixArg = "prefix-arg",
    PrefixHelpCommand = "prefix-help-command",
    PrefixNumericValue = "prefix-numeric-value",
    Priority = "priority",
    RealLastCommand = "real-last-command",
    RealThisCommand = "real-this-command",
    RedisplayAdhocScrollInResizeMiniWindows = "redisplay-adhoc-scroll-in-resize-mini-windows",
    RedisplaySkipInitialFrame = "redisplay-skip-initial-frame",
    ResizeMiniFrames = "resize-mini-frames",
    ResizeMiniWindows = "resize-mini-windows",
    RightDividerWidth = "right-divider-width",
    RightFringe = "right-fringe",
    RiskyLocalVariable = "risky-local-variable",
    ScreenGamma = "screen-gamma",
    ScrollBarBackground = "scroll-bar-background",
    ScrollBarForeground = "scroll-bar-foreground",
    ScrollBarHeight = "scroll-bar-height",
    ScrollBarWidth = "scroll-bar-width",
    ScrollBarAdjustThumbPortion = "scroll-bar-adjust-thumb-portion",
    ScrollMinibufferConservatively = "scroll-minibuffer-conservatively",
    SetWindowStart = "set-window-start",
    SetWindowVscroll = "set-window-vscroll",
    Shaded = "shaded",
    SkipTaskbar = "skip-taskbar",
    SpecialEventMap = "special-event-map",
    Sticky = "sticky",
    SwitchFrame = "switch-frame",
    TabBar = "tab-bar",
    TabBarButtonMargin = "tab-bar-button-margin",
    TabBarButtonRelief = "tab-bar-button-relief",
    TabBarLines = "tab-bar-lines",
    TabLine = "tab-line",
    TextQuotingStyle = "text-quoting-style",
    ThisCommand = "this-command",
    ThisCommandKeysShiftTranslated = "this-command-keys-shift-translated",
    ThisOriginalCommand = "this-original-command",
    TimerIdleList = "timer-idle-list",
    TimerList = "timer-list",
    Title = "title",
    ToolBar = "tool-bar",
    ToolBarLines = "tool-bar-lines",
    ToolBarPosition = "tool-bar-position",
    Tooltip = "tooltip",
    TopLevel = "top-level",
    TrackMouse = "track-mouse",
    TrailingWhitespace = "trailing-whitespace",
    TransientMarkMode = "transient-mark-mode",
    TranslateUpperCaseKeyBindings = "translate-upper-case-key-bindings",
    TruncateLines = "truncate-lines",
    TruncatePartialWidthWindows = "truncate-partial-width-windows",
    Undecorated = "undecorated",
    Undefined = "undefined",
    UndoAutoAddBoundary = "undo-auto--add-boundary",
    UndoAutoLastBoundaryCause = "undo-auto--last-boundary-cause",
    UndoAutoUndoablyChangedBuffers = "undo-auto--undoably-changed-buffers",
    UndoAutoAmalgamate = "undo-auto-amalgamate",
    Unevalled = "unevalled",
    UnreadCommandEvents = "unread-command-events",
    UnreadInputMethodEvents = "unread-input-method-events",
    UnreadPostInputMethodEvents = "unread-post-input-method-events",
    Unsplittable = "unsplittable",
    UseDefaultFontForSymbols = "use-default-font-for-symbols",
    UseFrameSynchronization = "use-frame-synchronization",
    VerticalBorder = "vertical-border",
    VerticalMotion = "vertical-motion",
    VerticalScrollBars = "vertical-scroll-bars",
    Visibility = "visibility",
    WaitForWm = "wait-for-wm",
    WheelDown = "wheel-down",
    WheelUp = "wheel-up",
    WhileNoInputIgnoreEvents = "while-no-input-ignore-events",
    Width = "width",
    Window = "window",
    WindowResizeMiniFrame = "window--resize-mini-frame",
    WindowResizeRootWindowVertically = "window--resize-root-window-vertically",
    WindowBufferChangeFunctions = "window-buffer-change-functions",
    WindowConfigurationChangeHook = "window-configuration-change-hook",
    WindowDivider = "window-divider",
    WindowDividerFirstPixel = "window-divider-first-pixel",
    WindowDividerLastPixel = "window-divider-last-pixel",
    WindowScrollFunctions = "window-scroll-functions",
    WindowSelectionChangeFunctions = "window-selection-change-functions",
    WindowSizeChangeFunctions = "window-size-change-functions",
    WindowStateChangeFunctions = "window-state-change-functions",
    WindowStateChangeHook = "window-state-change-hook",
    WindowSystem = "window-system",
    WindowTextPixelSize = "window-text-pixel-size",
    WordWrap = "word-wrap",
    WrapPrefix = "wrap-prefix",
    XCursorForePixel = "x-cursor-fore-pixel",
    XResourceClass = "x-resource-class",
    XResourceName = "x-resource-name",
    XScrollEventDeltaFactor = "x-scroll-event-delta-factor",
    XStretchCursor = "x-stretch-cursor",
    ZGroup = "z-group",

    // Turn-15: fixed spellings still reached by name on the keystroke rows
    // (typed conversions in the same commit). Appended so earlier ids stay
    // put; the compile-time checks still reject duplicates/keywords/seeds.
    AfterString = "after-string",
    AutoFillChars = "auto-fill-chars",
    AutoSaveNoMessage = "auto-save-no-message",
    BeforeString = "before-string",
    Border = "border",
    BufferInvisibilitySpec = "buffer-invisibility-spec",
    BufferReadOnly = "buffer-read-only",
    BufferUndoList = "buffer-undo-list",
    CloseTab = "close-tab",
    Concat = "concat",
    CopySequence = "copy-sequence",
    Curve = "curve",
    Columns = "columns",
    DisplayLineNumbers = "display-line-numbers",
    EolMnemonicDos = "eol-mnemonic-dos",
    Error = "error",
    EolMnemonicMac = "eol-mnemonic-mac",
    EolMnemonicUndecided = "eol-mnemonic-undecided",
    EolMnemonicUnix = "eol-mnemonic-unix",
    FormatMessage = "format-message",
    GetTextProperty = "get-text-property",
    GotoChar = "goto-char",
    Grave = "grave",
    HandleShiftSelection = "handle-shift-selection",
    HeaderLineActive = "header-line-active",
    HeaderLineFormat = "header-line-format",
    HeaderLineInactive = "header-line-inactive",
    HeaderLineIndentWidth = "header-line-indent-width",
    InhibitReadOnly = "inhibit-read-only",
    InitialWindowSystem = "initial-window-system",
    InhibitXResources = "inhibit-x-resources",
    InsertAndInherit = "insert-and-inherit",
    InternalAutoFill = "internal-auto-fill",
    InternalBorder = "internal-border",
    Margin = "margin",
    MarkActive = "mark-active",
    MenuItem = "menu-item",
    ModeLineActive = "mode-line-active",
    ModeLineFormat = "mode-line-format",
    ModeLineInactive = "mode-line-inactive",
    Mouse = "mouse",
    PostSelfInsertHook = "post-self-insert-hook",
    Propertize = "propertize",
    Quote = "quote",
    RegionExtractFunction = "region-extract-function",
    RunHooks = "run-hooks",
    ScrollBar = "scroll-bar",
    SelectActiveRegions = "select-active-regions",
    SelectionInhibitUpdateCommands = "selection-inhibit-update-commands",
    Straight = "straight",
    TabBarMakeKeymap1 = "tab-bar-make-keymap-1",
    TabLineFormat = "tab-line-format",
    UndoAutoThisCommandAmalgamating = "undo-auto--this-command-amalgamating",
    VisibleCursor = "visible-cursor",

    // GNU fns.c retains Qiv_auto even after Lisp uninterns its spelling.
    IvAuto = "iv-auto",

    // Face DEFSYMs (`src/xfaces.c:7463-7523`). Appended so every earlier
    // `SymId` stays put. These are the static objects `EQ` compares; a later
    // `unintern` + `intern` allocates a different symbol and must not retarget
    // the face code. Keyword spellings are the `FACE_DEFSYM_KEYWORDS` list.
    Unspecified = "unspecified",
    Reset = "reset",
    Normal = "normal",
    Line = "line",
    DoubleLine = "double-line",
    Wave = "wave",
    Dots = "dots",
    Dashes = "dashes",
    PressedButton = "pressed-button",
    ReleasedButton = "released-button",
    FlatButton = "flat-button",
    KeywordIgnoreDefface = ":ignore-defface",
    KeywordBold = ":bold",
    KeywordItalic = ":italic",
    KeywordPosition = ":position",
    KeywordColor = ":color",
    KeywordStyle = ":style",
    KeywordLineWidth = ":line-width",
    KeywordFamily = ":family",
    KeywordFoundry = ":foundry",
    KeywordWidth = ":width",
    KeywordHeight = ":height",
    KeywordWeight = ":weight",
    KeywordSlant = ":slant",
    KeywordUnderline = ":underline",
    KeywordInverseVideo = ":inverse-video",
    KeywordForeground = ":foreground",
    KeywordBackground = ":background",
    KeywordStipple = ":stipple",
    KeywordOverline = ":overline",
    KeywordStrikeThrough = ":strike-through",
    KeywordBox = ":box",
    KeywordFont = ":font",
    KeywordInherit = ":inherit",
    KeywordFontset = ":fontset",
    KeywordDistantForeground = ":distant-foreground",
    KeywordExtend = ":extend",

    // Static `Qtab_line_inactive` / `Qtab_line_active`
    // (src/xfaces.c:7541-7542). `lookup_basic_face` loads those objects
    // (src/xfaces.c:5198-5199) and `realize_named_face` realizes them
    // (src/xfaces.c:5980-5981). Appended so every earlier `SymId` stays put.
    // A later unintern + intern allocates a different symbol and must not
    // retarget the role. `Qmargin` is the earlier `WellKnown::Margin`.
    TabLineInactive = "tab-line-inactive",
    TabLineActive = "tab-line-active",

    // emacs.c:3483: Fkill_emacs retains this original DEFSYM after unintern.
    KillEmacsHook = "kill-emacs-hook",

    // emacs.c:3484: interactive shutdown calls the original function symbol.
    RunHookQueryErrorWithTimeout = "run-hook-query-error-with-timeout",

    // GNU Vauto_save_list_file_name retains its original DEFVAR identity.
    // Append only: unintern/reintern must not retarget this native role.
    AutoSaveListFileName = "auto-save-list-file-name",

    // Native NS power-off events retain the symbol registered by ns-win.el's
    // system-key-alist (ns-win.el:177), even after unintern/reintern.
    NsPowerOff = "ns-power-off",

    // Fcoding_system_put compares against these original DEFSYM objects
    // (coding.c:11531-11572, declarations:11835-11842). Append only: every
    // earlier fixed ID stays unchanged, and reinterning a keyword cannot
    // retarget the compiled-attribute override role.
    KeywordCodingMnemonic = ":mnemonic",
    KeywordCodingDefaultChar = ":default-char",
    KeywordCodingAsciiCompatibleP = ":ascii-compatible-p",
    KeywordCodingDecodeTranslationTable = ":decode-translation-table",
    KeywordCodingEncodeTranslationTable = ":encode-translation-table",
    KeywordCodingPostReadConversion = ":post-read-conversion",
    KeywordCodingPreWriteConversion = ":pre-write-conversion",
    // Fdefine_coding_system_internal prepends this original QCcategory.
    KeywordCodingCategory = ":category",

    // Original QCname, process.c:8873; also retained by coding.c:12242.
    KeywordCodingName = ":name",
    // Startup intern/read objects, not GNU DEFSYM statics. Keep this suffix
    // in the explicitly cited BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS group.
    KeywordCodingType = ":coding-type",
    KeywordCodingForUnibyte = ":for-unibyte",
    KeywordCodingDocstring = ":docstring",
    KeywordCodingEolType = ":eol-type",
    KeywordCodingCharsetList = ":charset-list",
    KeywordCodingMimeCharset = ":mime-charset",

    // Image property DEFSYMs retain their objects after unintern/reintern.
    // Shared face keywords keep their earlier ids; all spellings already
    // belong to the GNU initial symbol surface. Append only.
    KeywordType = ":type",
    KeywordFile = ":file",
    KeywordData = ":data",
    KeywordMaxWidth = ":max-width",
    KeywordMaxHeight = ":max-height",
    KeywordScale = ":scale",
    KeywordAscent = ":ascent",
    KeywordMargin = ":margin",
    KeywordRelief = ":relief",
    KeywordConversion = ":conversion",
    KeywordColorSymbols = ":color-symbols",
    KeywordHeuristicMask = ":heuristic-mask",
    KeywordIndex = ":index",
    KeywordCrop = ":crop",
    KeywordRotation = ":rotation",
    KeywordMatrix = ":matrix",
    KeywordTransformSmoothing = ":transform-smoothing",
    KeywordColorAdjustment = ":color-adjustment",
    KeywordMask = ":mask",
    KeywordFlip = ":flip",
    KeywordLoader = ":loader",
    KeywordPtWidth = ":pt-width",
    KeywordPtHeight = ":pt-height",
    KeywordBaseUri = ":base-uri",
    KeywordCss = ":css",
    KeywordAnimateBuffer = ":animate-buffer",
    KeywordAnimateTardiness = ":animate-tardiness",
    KeywordAnimatePosition = ":animate-position",
    KeywordFormat = ":format",

    // GNU `DEFVAR_LISP ("make-pointer-invisible", Vmake_pointer_invisible, ...)`
    // (src/frame.c:7495). Read on the `self-insert-command` hot path via
    // `special_variable_value_by_id` without per-call string hashing, and
    // retains the original symbol identity after unintern/reintern. Append only.
    MakePointerInvisible = "make-pointer-invisible",

    // GNU buffer.c:6135 retains this primitive identity as Qset_buffer_multibyte.
    // The edit host invokes its canonical native body by id. Append only.
    SetBufferMultibyte = "set-buffer-multibyte",

    // GNU `src/fns.c:6738-6751` hash-table DEFSYMs. Compile-time constant
    // identities preserve GNU `BASE_EQ` semantics across unintern/reintern and
    // pdump restore without runtime `OnceLock` caches. Append only.
    Eq = "eq",
    Eql = "eql",
    Equal = "equal",
    KeywordTest = ":test",
    KeywordSize = ":size",
    KeywordPurecopy = ":purecopy",
    KeywordRehashSize = ":rehash-size",
    KeywordRehashThreshold = ":rehash-threshold",
    KeywordWeakness = ":weakness",
    Key = "key",
    Value = "value",
    HashTableTest = "hash-table-test",
    KeyOrValue = "key-or-value",
    KeyAndValue = "key-and-value",
    ActivateMarkHook = "activate-mark-hook",
    GuiSetSelection = "gui-set-selection",
    PostSelectRegionHook = "post-select-region-hook",
    Primary = "PRIMARY",
    SavedRegionSelection = "saved-region-selection",
    TtySelectActiveRegions = "tty-select-active-regions",
    XtermSetSelection = "xterm--set-selection",
}

#[cfg(test)]
mod coding_keyword_tests {
    use super::*;

    #[test]
    fn coding_keyword_allowlist_remains_explicit() {
        assert!(names_exclude_seeds_and_keywords(CODING_DEFSYM_KEYWORDS));
        assert!(names_exclude_seeds_and_keywords(
            BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS
        ));
        assert!(keyword_groups_are_disjoint(
            CODING_DEFSYM_KEYWORDS,
            BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS
        ));
        assert!(!keyword_groups_are_disjoint(&[":name"], &[":name"]));
        assert!(keyword_group_is_seeded(
            NAMES,
            BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS
        ));
        assert!(!names_exclude_seeds_and_keywords(&[":unknown-coding-key"]));
        assert!(!names_exclude_seeds_and_keywords(&["nil"]));
        assert!(!names_exclude_seeds_and_keywords(&["t"]));
        assert!(!names_exclude_seeds_and_keywords(&["unbound"]));
    }
}

#[cfg(test)]
mod bootstrap_coding_keyword_citations {
    use super::*;

    const PINNED: &str = "a360712c9d272d950d8d8255ef74570f7e90b7d9";

    enum Origin {
        CIntern {
            line: usize,
        },
        PreloadedLisp {
            file: &'static str,
            line: usize,
            loadup_line: usize,
            load_needle: &'static str,
        },
    }
    struct Citation {
        spelling: &'static str,
        needle: &'static str,
        origin: Origin,
    }
    const CITATIONS: &[Citation] = &[
        Citation {
            spelling: ":coding-type",
            needle: "intern_c_string (\":coding-type\")",
            origin: Origin::CIntern { line: 12246 },
        },
        Citation {
            spelling: ":for-unibyte",
            needle: "intern_c_string (\":for-unibyte\")",
            origin: Origin::CIntern { line: 12252 },
        },
        Citation {
            spelling: ":docstring",
            needle: "intern_c_string (\":docstring\")",
            origin: Origin::CIntern { line: 12254 },
        },
        Citation {
            spelling: ":eol-type",
            needle: "intern_c_string (\":eol-type\")",
            origin: Origin::CIntern { line: 12261 },
        },
        Citation {
            spelling: ":charset-list",
            needle: "intern_c_string (\":charset-list\")",
            origin: Origin::CIntern { line: 12272 },
        },
        Citation {
            spelling: ":mime-charset",
            needle: ":mime-charset 'iso-8859-1)",
            origin: Origin::PreloadedLisp {
                file: "lisp/international/mule-conf.el",
                line: 1368,
                loadup_line: 134,
                load_needle: "(load \"international/mule-conf\")",
            },
        },
    ];

    #[test]
    fn bootstrap_coding_keyword_provenance_is_explicit() {
        let names: Vec<_> = CITATIONS.iter().map(|row| row.spelling).collect();
        assert_eq!(names, BOOTSTRAP_CODING_PLIST_LITERAL_KEYWORDS);
        for row in CITATIONS {
            assert!(row.needle.contains(row.spelling));
            assert!(!keyword_list_contains(CODING_DEFSYM_KEYWORDS, row.spelling));
            match row.origin {
                Origin::CIntern { line } => assert!(line > 0),
                Origin::PreloadedLisp {
                    file,
                    line,
                    loadup_line,
                    load_needle,
                } => {
                    assert!(file.starts_with("lisp/") && file.ends_with(".el"));
                    assert!(line > 0 && loadup_line > 0);
                    let stem = file
                        .strip_prefix("lisp/")
                        .unwrap()
                        .strip_suffix(".el")
                        .unwrap();
                    assert_eq!(load_needle, format!("(load \"{stem}\")"));
                }
            }
        }
    }

    #[test]
    fn bootstrap_coding_keyword_citations_match_pinned_source() {
        let Some(root) = std::env::var_os("GNU_EMACS_SOURCE") else {
            eprintln!("SKIP bootstrap coding keyword citations: set GNU_EMACS_SOURCE");
            return;
        };
        let root = std::path::PathBuf::from(root);
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("read source revision");
        assert!(head.status.success());
        assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), PINNED);
        let check = |file: &str, line: usize, needle: &str| {
            let text = std::fs::read_to_string(root.join(file)).expect("read cited GNU source");
            let actual = text.split('\n').nth(line - 1).expect("cited LF line");
            assert!(
                actual.contains(needle),
                "{file}:{line}: {actual:?} lacks {needle:?}"
            );
        };
        check("src/process.c", 8873, "DEFSYM (QCname, \":name\");");
        let name = crate::intern::gnu_defsyms_generated::GNU_DEFSYMS_BY_SPELLING
            .iter()
            .find(|(name, _)| *name == ":name")
            .expect("QCname is a real DEFSYM");
        assert_eq!(
            name.1.0, 7,
            "source profile mask, not a platform runtime attestation"
        );
        for row in CITATIONS {
            match row.origin {
                Origin::CIntern { line } => {
                    check("src/coding.c", line, row.needle);
                    let literal = crate::intern::gnu_defsyms_generated::GNU_C_INTERNS_BY_SPELLING
                        .iter()
                        .find(|(name, _)| *name == row.spelling)
                        .expect("startup C intern ledger row");
                    assert_eq!(literal.1.0, 7, "source profile mask only");
                }
                Origin::PreloadedLisp {
                    file,
                    line,
                    loadup_line,
                    load_needle,
                } => {
                    check(file, line, row.needle);
                    check("lisp/loadup.el", loadup_line, load_needle);
                }
            }
        }
    }
}

#[cfg(test)]
mod image_keyword_tests {
    use super::*;

    #[test]
    fn image_suffix_follows_existing_coding_keyword_ids() {
        let coding = [
            WellKnown::KeywordCodingMnemonic,
            WellKnown::KeywordCodingDefaultChar,
            WellKnown::KeywordCodingAsciiCompatibleP,
            WellKnown::KeywordCodingDecodeTranslationTable,
            WellKnown::KeywordCodingEncodeTranslationTable,
            WellKnown::KeywordCodingPostReadConversion,
            WellKnown::KeywordCodingPreWriteConversion,
            WellKnown::KeywordCodingCategory,
            WellKnown::KeywordCodingName,
            WellKnown::KeywordCodingType,
            WellKnown::KeywordCodingForUnibyte,
            WellKnown::KeywordCodingDocstring,
            WellKnown::KeywordCodingEolType,
            WellKnown::KeywordCodingCharsetList,
            WellKnown::KeywordCodingMimeCharset,
        ];
        for (offset, keyword) in coding.into_iter().enumerate() {
            assert_eq!(
                keyword.id().0,
                WellKnown::NsPowerOff.id().0 + 1 + offset as u32
            );
        }
        assert_eq!(
            WellKnown::KeywordType.id().0,
            WellKnown::KeywordCodingMimeCharset.id().0 + 1,
        );
        assert_eq!(
            WellKnown::KeywordFormat.id().0,
            WellKnown::KeywordAnimatePosition.id().0 + 1,
        );
        assert_eq!(
            WellKnown::MakePointerInvisible.id().0,
            WellKnown::KeywordFormat.id().0 + 1,
        );
        assert_eq!(
            WellKnown::SetBufferMultibyte.id().0,
            WellKnown::MakePointerInvisible.id().0 + 1,
        );
        let hash_table_syms = [
            WellKnown::Eq,
            WellKnown::Eql,
            WellKnown::Equal,
            WellKnown::KeywordTest,
            WellKnown::KeywordSize,
            WellKnown::KeywordPurecopy,
            WellKnown::KeywordRehashSize,
            WellKnown::KeywordRehashThreshold,
            WellKnown::KeywordWeakness,
            WellKnown::Key,
            WellKnown::Value,
            WellKnown::HashTableTest,
            WellKnown::KeyOrValue,
            WellKnown::KeyAndValue,
        ];
        for (offset, sym) in hash_table_syms.into_iter().enumerate() {
            assert_eq!(
                sym.id().0,
                WellKnown::SetBufferMultibyte.id().0 + 1 + offset as u32
            );
        }
        let after_command_syms = [
            WellKnown::ActivateMarkHook,
            WellKnown::GuiSetSelection,
            WellKnown::PostSelectRegionHook,
            WellKnown::Primary,
            WellKnown::SavedRegionSelection,
            WellKnown::TtySelectActiveRegions,
            WellKnown::XtermSetSelection,
        ];
        for (offset, sym) in after_command_syms.into_iter().enumerate() {
            assert_eq!(
                sym.id().0,
                WellKnown::KeyAndValue.id().0 + 1 + offset as u32
            );
        }
        assert_eq!(
            WellKnown::XtermSetSelection.id().0,
            FIRST_ID + WellKnown::COUNT as u32 - 1,
        );
    }

    #[test]
    fn hash_table_keywords_are_seeded_and_disjoint() {
        assert!(names_are_unique(HASH_TABLE_DEFSYM_KEYWORDS));
        assert!(keyword_group_is_seeded(NAMES, HASH_TABLE_DEFSYM_KEYWORDS));
        assert!(names_exclude_seeds_and_keywords(HASH_TABLE_DEFSYM_KEYWORDS));
        assert!(!names_exclude_seeds_and_keywords(&[":unknown-hash-key"]));
    }

    #[test]
    fn image_keywords_share_existing_face_ids_without_duplicate_seeds() {
        let shared = [
            WellKnown::KeywordWidth,
            WellKnown::KeywordHeight,
            WellKnown::KeywordForeground,
            WellKnown::KeywordBackground,
        ];
        let overlap: Vec<_> = IMAGE_DEFSYM_KEYWORDS
            .iter()
            .copied()
            .filter(|name| keyword_list_contains(FACE_DEFSYM_KEYWORDS, name))
            .collect();
        assert_eq!(overlap, shared.map(WellKnown::name));
        for keyword in shared {
            assert_eq!(
                NAMES.iter().filter(|&&name| name == keyword.name()).count(),
                1
            );
            assert!(keyword.id().0 < WellKnown::KeywordCodingMnemonic.id().0);
        }
        assert!(names_are_unique(IMAGE_DEFSYM_KEYWORDS));
        assert!(keyword_group_is_seeded(NAMES, IMAGE_DEFSYM_KEYWORDS));
        assert!(names_exclude_seeds_and_keywords(IMAGE_DEFSYM_KEYWORDS));
        assert!(!names_exclude_seeds_and_keywords(&[":unknown-image-key"]));
    }
}
