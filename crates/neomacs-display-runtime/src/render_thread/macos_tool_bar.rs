//! Native macOS per-window external `NSToolbar` (`src/nsmenu.m:1095-1411`,
//! `src/nsterm.m:9220-9256, 9838-9870`, `src/nsterm.h:1062-1078`).
//!
//! Runs strictly on the AppKit/winit OS main thread (push-only from Main: zero
//! synchronous AppKit -> Lisp pulls, zero Lisp values off Main, zero TLS /
//! statics).
//!
//! - `MacosToolBarHost` lives on `GuiFrameWindowManager` and owns the shared
//!   decoded-image cache, pending pre-realization snapshots, modifier policy,
//!   and optional `gui-test-control` channel.
//! - Each realized top-level decorated macOS `GuiFrameNativeWindowState` owns
//!   its own `Option<WindowToolBarState>` (`NeomacsToolbar` +
//!   `NeomacsToolBarDelegate`).
//! - Every button is a `NeomacsToolBarItem` subclass with a stable identifier
//!   keyed by item key (matching GNU `EmacsToolbar`, `src/nsmenu.m:1330-1358`)
//!   that updates enablement/label/tooltip/image in place without rebuilding
//!   the toolbar on enable/selected changes.
//! - Clicks read `NSApp.currentEvent.modifierFlags` cooked through
//!   `ModifierPolicy` (`ModifierEventKind::Mouse`, GNU `nsterm.m:9230-9236`)
//!   and route back to Main via blocking `input_tx.send(NativeToolBarSelection)`.

use crate::backend::wgpu::NEOMACS_HYPER_MASK;
use crate::thread_comm::InputEvent;
use crossbeam_channel::Sender;
use neomacs_display_protocol::tool_bar::{NativeToolBarItem, NativeToolBarSnapshot};
use neomacs_display_protocol::ui_types::{ToolBarImageSource, ToolBarItemType};
use neomacs_display_protocol::{
    EmacsModifierKey, ModifierEventKind, ModifierPolicy, ModifierSideState, PhysicalModifierKey,
    RawModifiers, TransportModifierBit,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSBitmapFormat, NSBitmapImageRep, NSCalibratedRGBColorSpace,
    NSEventModifierFlags, NSImage, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode,
    NSToolbarItem, NSToolbarSizeMode, NSView, NSWindow, NSWindowButton, NSWindowStyleMask,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

#[cfg(feature = "gui-test-control")]
use crossbeam_channel::Receiver;
#[cfg(feature = "gui-test-control")]
use neomacs_display_protocol::tool_bar::{NativeToolBarInspectFrame, NativeToolBarInspectItem};
#[cfg(feature = "gui-test-control")]
use std::path::PathBuf;
#[cfg(feature = "gui-test-control")]
use std::sync::{Arc, Condvar, Mutex};

/// Logical point size for `NSToolbarSizeModeSmall` icons (matches GNU
/// `EmacsToolbar` compact 20 px external toolbar chrome on macOS).
const TOOLBAR_ICON_POINT_SIZE: f64 = 16.0;
/// Backing raster size (2x Retina) for decoded SVG/XPM/PNG toolbar icons.
const TOOLBAR_ICON_RASTER_PX: u32 = 32;

struct ToolBarItemIvars {
    generation: Cell<u64>,
    frame_id: Cell<u64>,
    item_id: Cell<u32>,
    enabled_flag: Cell<bool>,
    is_toggle: Cell<bool>,
    selected: Cell<bool>,
    key: RefCell<String>,
    image_source: RefCell<Option<ToolBarImageSource>>,
}

define_class!(
    // SAFETY:
    // - `NSToolbarItem` is a valid AppKit superclass for custom toolbar buttons.
    // - `NeomacsToolBarItem` is main-thread-only and stores only plain Rust
    //   data (zero Lisp values).
    #[unsafe(super(NSToolbarItem))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ToolBarItemIvars]
    struct NeomacsToolBarItem;

    // SAFETY: `NSToolbarItem` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsToolBarItem {}

    impl NeomacsToolBarItem {
        /// Override `-[NSToolbarItem validate]` so AppKit's automatic toolbar
        /// validation never re-enables a `:enable nil` button.
        #[unsafe(method(validate))]
        fn validate_item(&self) {
            self.setEnabled(self.ivars().enabled_flag.get());
        }
    }
);

impl NeomacsToolBarItem {
    fn new(
        mtm: MainThreadMarker,
        identifier: &NSString,
        generation: u64,
        frame_id: u64,
        item: &NativeToolBarItem,
    ) -> Retained<Self> {
        let is_toggle = matches!(
            item.item_type,
            ToolBarItemType::Toggle | ToolBarItemType::Radio
        );
        let this = Self::alloc(mtm).set_ivars(ToolBarItemIvars {
            generation: Cell::new(generation),
            frame_id: Cell::new(frame_id),
            item_id: Cell::new(item.item_id),
            enabled_flag: Cell::new(item.enabled),
            is_toggle: Cell::new(is_toggle),
            selected: Cell::new(item.selected),
            key: RefCell::new(item.key.clone()),
            image_source: RefCell::new(None),
        });
        // SAFETY: `initWithItemIdentifier:` is `NSToolbarItem`'s designated initializer.
        unsafe { msg_send![super(this), initWithItemIdentifier: identifier] }
    }

    fn update_in_place(
        &self,
        generation: u64,
        frame_id: u64,
        item: &NativeToolBarItem,
        ns_image: Option<&NSImage>,
    ) {
        let ivars = self.ivars();
        ivars.generation.set(generation);
        ivars.frame_id.set(frame_id);
        ivars.item_id.set(item.item_id);
        ivars.enabled_flag.set(item.enabled);
        ivars.is_toggle.set(matches!(
            item.item_type,
            ToolBarItemType::Toggle | ToolBarItemType::Radio
        ));
        ivars.selected.set(item.selected);
        if ivars.key.borrow().as_str() != item.key {
            *ivars.key.borrow_mut() = item.key.clone();
        }
        if self.label().to_string() != item.label {
            let label_ns = NSString::from_str(&item.label);
            self.setLabel(&label_ns);
            self.setPaletteLabel(&label_ns);
        }
        let current_tip = self.toolTip().map(|s| s.to_string()).unwrap_or_default();
        if current_tip != item.help {
            if !item.help.is_empty() {
                let help_ns = NSString::from_str(&item.help);
                self.setToolTip(Some(&help_ns));
            } else {
                self.setToolTip(None);
            }
        }
        if *ivars.image_source.borrow() != item.image {
            self.setImage(ns_image);
            *ivars.image_source.borrow_mut() = item.image.clone();
        }
        self.setEnabled(item.enabled);
    }
}

struct NeomacsToolbarIvars {}

define_class!(
    // SAFETY:
    // - `NSToolbar` is a valid AppKit superclass.
    // - `NeomacsToolbar` mirrors GNU `EmacsToolbar` (`src/nsmenu.m:1362-1365`)
    //   by overriding `validateVisibleItems` as a no-op so AppKit never
    //   auto-enables disabled items.
    #[unsafe(super(NSToolbar))]
    #[thread_kind = MainThreadOnly]
    #[ivars = NeomacsToolbarIvars]
    struct NeomacsToolbar;

    // SAFETY: `NSToolbar` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsToolbar {}

    impl NeomacsToolbar {
        #[unsafe(method(validateVisibleItems))]
        fn validate_visible_items(&self) {
            // Intentionally empty: matches GNU `EmacsToolbar::validateVisibleItems`
            // (`src/nsmenu.m:1362-1365`). Enablement is pushed explicitly by Main.
        }
    }
);

impl NeomacsToolbar {
    fn new(mtm: MainThreadMarker, identifier: &NSString) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NeomacsToolbarIvars {});
        // SAFETY: `initWithIdentifier:` is `NSToolbar`'s designated initializer.
        unsafe { msg_send![super(this), initWithIdentifier: identifier] }
    }
}

struct ToolBarDelegateIvars {
    frame_id: u64,
    input_tx: Sender<InputEvent>,
    modifier_policy: Rc<Cell<ModifierPolicy>>,
    identifiers: RefCell<Vec<Retained<NSString>>>,
    items: RefCell<HashMap<String, Retained<NeomacsToolBarItem>>>,
    #[cfg(feature = "gui-test-control")]
    test_modifier_override: Cell<Option<NSEventModifierFlags>>,
}

define_class!(
    // SAFETY:
    // - `NSObject` is a valid superclass for an AppKit `NSToolbarDelegate` / target.
    // - `NeomacsToolBarDelegate` is main-thread-only and holds only plain Rust /
    //   Retained AppKit objects (zero Lisp values).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ToolBarDelegateIvars]
    struct NeomacsToolBarDelegate;

    // SAFETY: `NSObject` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsToolBarDelegate {}

    // SAFETY: Methods match AppKit `NSToolbarDelegate` selectors on main thread.
    unsafe impl NSToolbarDelegate for NeomacsToolBarDelegate {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item_for_identifier(
            &self,
            _toolbar: &NSToolbar,
            item_identifier: &NSString,
            _flag: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            let id_str = item_identifier.to_string();
            self.ivars()
                .items
                .borrow()
                .get(&id_str)
                .map(|item| item.clone().into_super())
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn toolbar_default_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSString>> {
            let ids = self.ivars().identifiers.borrow();
            let refs: Vec<&NSString> = ids.iter().map(|s| s.as_ref()).collect();
            NSArray::from_slice(&refs)
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn toolbar_allowed_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSString>> {
            let ids = self.ivars().identifiers.borrow();
            let refs: Vec<&NSString> = ids.iter().map(|s| s.as_ref()).collect();
            NSArray::from_slice(&refs)
        }
    }

    impl NeomacsToolBarDelegate {
        #[unsafe(method(neomacsToolBarAction:))]
        fn tool_bar_action(&self, sender: Option<&NSToolbarItem>) {
            let Some(item) = sender else {
                return;
            };
            if !item.isEnabled() {
                tracing::debug!("macOS toolbar rejected disabled NSToolbarItem click");
                return;
            }
            let Some(stamped) = item.downcast_ref::<NeomacsToolBarItem>() else {
                tracing::debug!("macOS toolbar rejected unstamped/foreign NSToolbarItem click");
                return;
            };
            let ivars = stamped.ivars();
            let generation = ivars.generation.get();
            let frame_id = ivars.frame_id.get();
            let item_id = ivars.item_id.get();
            if !ivars.enabled_flag.get() || generation == 0 || item_id == 0 {
                return;
            }
            let modifiers = self.current_click_modifiers();
            // Blocking send matches `RenderComms::send_input`: never silently
            // drop a user's toolbar click when the input channel is momentarily full.
            if let Err(err) = self.ivars().input_tx.send(
                InputEvent::NativeToolBarSelection {
                    generation,
                    frame_id,
                    item_id,
                    modifiers,
                },
            ) {
                tracing::warn!(
                    "macOS toolbar selection dropped because input channel disconnected: {:?}",
                    err.0
                );
            }
        }

        #[unsafe(method(neomacsToggleToolBar:))]
        fn toggle_toolbar(&self, _sender: Option<&AnyObject>) {
            let frame_id = self.ivars().frame_id;
            if let Err(err) = self.ivars().input_tx.send(
                InputEvent::NativeToolBarToggle {
                    emacs_frame_id: frame_id,
                },
            ) {
                tracing::warn!(
                    "macOS toolbar toggle dropped because input channel disconnected: {:?}",
                    err.0
                );
            }
        }

        #[unsafe(method(validateToolbarItem:))]
        fn validate_toolbar_item(&self, item: &NSToolbarItem) -> bool {
            item.downcast_ref::<NeomacsToolBarItem>()
                .map_or(false, |stamped| stamped.ivars().enabled_flag.get())
        }
    }
);

impl NeomacsToolBarDelegate {
    fn new(
        mtm: MainThreadMarker,
        frame_id: u64,
        input_tx: Sender<InputEvent>,
        modifier_policy: Rc<Cell<ModifierPolicy>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ToolBarDelegateIvars {
            frame_id,
            input_tx,
            modifier_policy,
            identifiers: RefCell::new(Vec::new()),
            items: RefCell::new(HashMap::new()),
            #[cfg(feature = "gui-test-control")]
            test_modifier_override: Cell::new(None),
        });
        // SAFETY: designated `NSObject` initializer after ivar setup.
        unsafe { msg_send![super(this), init] }
    }

    fn current_click_modifiers(&self) -> u32 {
        #[cfg(feature = "gui-test-control")]
        let flags = if let Some(override_flags) = self.ivars().test_modifier_override.take() {
            override_flags
        } else {
            current_app_event_modifier_flags()
        };
        #[cfg(not(feature = "gui-test-control"))]
        let flags = current_app_event_modifier_flags();

        cook_ns_event_modifier_flags(flags, &self.ivars().modifier_policy.get())
    }
}

fn current_app_event_modifier_flags() -> NSEventModifierFlags {
    let Some(mtm) = MainThreadMarker::new() else {
        return NSEventModifierFlags::empty();
    };
    let app = NSApplication::sharedApplication(mtm);
    app.currentEvent()
        .map_or(NSEventModifierFlags::empty(), |event| event.modifierFlags())
}

// Device-dependent left/right modifier bits from IOKit/hidsystem/IOLLEvent.h,
// matching GNU `src/nsterm.m:350-370` (`NSLeftControlKeyMask`..`NSRightAlternateKeyMask`).
const NS_DEVICE_LEFT_CTL_MASK: usize = 0x000001;
const NS_DEVICE_RIGHT_CTL_MASK: usize = 0x002000;
const NS_DEVICE_LEFT_CMD_MASK: usize = 0x000008;
const NS_DEVICE_RIGHT_CMD_MASK: usize = 0x000010;
const NS_DEVICE_LEFT_ALT_MASK: usize = 0x000020;
const NS_DEVICE_RIGHT_ALT_MASK: usize = 0x000040;

fn side_state_from_ns_flags(
    flags: NSEventModifierFlags,
    family: NSEventModifierFlags,
    left_bit: usize,
    right_bit: usize,
) -> Option<ModifierSideState> {
    if !flags.contains(family) {
        return None;
    }
    let raw = flags.bits();
    let left = (raw & left_bit) != 0;
    let right = (raw & right_bit) != 0;
    Some(match (left, right) {
        (true, true) => ModifierSideState::Both,
        (true, false) => ModifierSideState::LeftOnly,
        (false, true) => ModifierSideState::RightOnly,
        (false, false) => ModifierSideState::Unknown,
    })
}

const fn emacs_modifier_key_to_mask(key: EmacsModifierKey) -> u32 {
    match key {
        EmacsModifierKey::Alt => TransportModifierBit::Alt.mask(),
        EmacsModifierKey::Ctrl => TransportModifierBit::Ctrl.mask(),
        EmacsModifierKey::Hyper => TransportModifierBit::Hyper.mask(),
        EmacsModifierKey::Meta => TransportModifierBit::Meta.mask(),
        EmacsModifierKey::Super => TransportModifierBit::Super.mask(),
    }
}

/// Cook AppKit `NSEventModifierFlags` through `ModifierPolicy` with
/// `ModifierEventKind::Mouse`, matching GNU `EV_MODIFIERS2` / `EV_MODIFIERS`
/// (`src/nsterm.m:350-425, 9235`) including left/right physical side masks and
/// `ns-function-modifier` (`NSEventModifierFlags::Function`).
fn cook_ns_event_modifier_flags(flags: NSEventModifierFlags, policy: &ModifierPolicy) -> u32 {
    let raw = RawModifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: side_state_from_ns_flags(
            flags,
            NSEventModifierFlags::Control,
            NS_DEVICE_LEFT_CTL_MASK,
            NS_DEVICE_RIGHT_CTL_MASK,
        ),
        command: side_state_from_ns_flags(
            flags,
            NSEventModifierFlags::Command,
            NS_DEVICE_LEFT_CMD_MASK,
            NS_DEVICE_RIGHT_CMD_MASK,
        ),
        option: side_state_from_ns_flags(
            flags,
            NSEventModifierFlags::Option,
            NS_DEVICE_LEFT_ALT_MASK,
            NS_DEVICE_RIGHT_ALT_MASK,
        ),
    };
    let mut bits = policy.cook(raw, ModifierEventKind::Mouse).bits();
    if flags.contains(NSEventModifierFlags::Function)
        && let Some(fn_key) = policy
            .assignment(PhysicalModifierKey::Function)
            .for_kind(ModifierEventKind::Mouse)
    {
        bits |= emacs_modifier_key_to_mask(fn_key);
    }
    if flags.contains(NSEventModifierFlags::Help) {
        bits |= NEOMACS_HYPER_MASK;
    }
    bits
}

/// Per-window native macOS `NSToolbar` owner stored directly on
/// `GuiFrameNativeWindowState` (zero TLS / zero statics).
pub(super) struct WindowToolBarState {
    toolbar: Retained<NeomacsToolbar>,
    delegate: Retained<NeomacsToolBarDelegate>,
    active_identifiers: Vec<String>,
    last_snapshot: NativeToolBarSnapshot,
    attached: bool,
}

/// Render-thread owner for macOS `NSToolbar` coordination, stored directly on
/// `GuiFrameWindowManager` (zero TLS / zero statics).
pub(super) struct MacosToolBarHost {
    input_tx: Option<Sender<InputEvent>>,
    modifier_policy: Rc<Cell<ModifierPolicy>>,
    pending_snapshots: HashMap<u64, NativeToolBarSnapshot>,
    image_cache: HashMap<ToolBarImageSource, Option<Retained<NSImage>>>,
    #[cfg(feature = "gui-test-control")]
    test_control: Option<ToolBarTestControlState>,
}

impl Default for MacosToolBarHost {
    fn default() -> Self {
        Self {
            input_tx: None,
            modifier_policy: Rc::new(Cell::new(ModifierPolicy::gnu_ns_default())),
            pending_snapshots: HashMap::new(),
            image_cache: HashMap::new(),
            #[cfg(feature = "gui-test-control")]
            test_control: None,
        }
    }
}

impl MacosToolBarHost {
    /// Initialize the macOS `NSToolbar` host on the AppKit main thread.
    pub(super) fn install(&mut self, input_tx: &Sender<InputEvent>, proxy: EventLoopProxy) {
        if self.input_tx.is_some() {
            return;
        }
        let Some(_mtm) = MainThreadMarker::new() else {
            tracing::warn!("macOS toolbar install called off the main thread");
            return;
        };
        #[cfg(feature = "gui-test-control")]
        {
            self.test_control = start_test_control_watcher(proxy);
        }
        #[cfg(not(feature = "gui-test-control"))]
        let _ = proxy;
        self.input_tx = Some(input_tx.clone());
    }

    pub(super) fn set_modifier_policy(&self, policy: ModifierPolicy) {
        self.modifier_policy.set(policy);
    }

    /// Queue a snapshot for a frame whose `NSWindow` is not realized yet.
    pub(super) fn queue_pending_snapshot(&mut self, snapshot: NativeToolBarSnapshot) {
        self.pending_snapshots.insert(snapshot.frame_id, snapshot);
    }

    /// Apply a pushed `NativeToolBarSnapshot` to a live `NSWindow` and its
    /// per-window `WindowToolBarState` slot.
    pub(super) fn apply_snapshot(
        &mut self,
        window: &dyn Window,
        decorated: bool,
        slot: &mut Option<WindowToolBarState>,
        snapshot: NativeToolBarSnapshot,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        if self.input_tx.is_none() {
            self.pending_snapshots.insert(snapshot.frame_id, snapshot);
            return false;
        }
        let Some(native) = native_window_from_winit(window, mtm) else {
            self.pending_snapshots.insert(snapshot.frame_id, snapshot);
            return false;
        };
        self.pending_snapshots.remove(&snapshot.frame_id);
        self.apply_snapshot_to_native_window(mtm, &native, decorated, slot, snapshot);
        true
    }

    /// Apply any pending toolbar snapshot once a newly created `NSWindow` becomes active.
    pub(super) fn apply_pending_for_window(
        &mut self,
        frame_id: u64,
        window: &dyn Window,
        decorated: bool,
        slot: &mut Option<WindowToolBarState>,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        if self.input_tx.is_none() {
            return false;
        }
        let Some(snapshot) = self.pending_snapshots.remove(&frame_id) else {
            return false;
        };
        let Some(native) = native_window_from_winit(window, mtm) else {
            self.pending_snapshots.insert(frame_id, snapshot);
            return false;
        };
        self.apply_snapshot_to_native_window(mtm, &native, decorated, slot, snapshot);
        true
    }

    /// Reconcile `NSToolbar` attachment when a window toggles `undecorated` (`t` / `nil`).
    ///
    /// Matches GNU `src/nsterm.m:9840-9844`: undecorated / borderless windows have
    /// no attached `NSToolbar` (`tool-bar-size = (0 . 0)`), and re-decorating
    /// restores the toolbar if `tool-bar-lines > 0`.
    pub(super) fn sync_window_decorations(
        &mut self,
        window: &dyn Window,
        decorated: bool,
        slot: &mut Option<WindowToolBarState>,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(native) = native_window_from_winit(window, mtm) else {
            return;
        };
        let Some(snapshot) = slot.as_ref().map(|entry| entry.last_snapshot.clone()) else {
            if !decorated && native.toolbar().is_some() {
                native.setToolbar(None);
            }
            return;
        };
        self.apply_snapshot_to_native_window(mtm, &native, decorated, slot, snapshot);
    }

    /// Release per-frame `NSToolbar` state when a top-level macOS window is destroyed.
    pub(super) fn remove_window(
        &mut self,
        frame_id: u64,
        window: Option<&dyn Window>,
        slot: Option<&mut Option<WindowToolBarState>>,
    ) {
        self.pending_snapshots.remove(&frame_id);
        if let Some(slot) = slot {
            *slot = None;
        }
        if let (Some(mtm), Some(window)) = (MainThreadMarker::new(), window)
            && let Some(native) = native_window_from_winit(window, mtm)
            && native.toolbar().is_some()
        {
            native.setToolbar(None);
        }
    }

    fn apply_snapshot_to_native_window(
        &mut self,
        mtm: MainThreadMarker,
        native: &NSWindow,
        decorated: bool,
        slot: &mut Option<WindowToolBarState>,
        snapshot: NativeToolBarSnapshot,
    ) {
        let Some(input_tx) = self.input_tx.clone() else {
            return;
        };
        let frame_id = snapshot.frame_id;
        let should_show =
            decorated && snapshot.visible && native.styleMask() != NSWindowStyleMask::Borderless;

        // Decode images first so `self.image_cache` can be updated cleanly.
        let decoded_items: Vec<(&NativeToolBarItem, Retained<NSImage>)> = if should_show {
            snapshot
                .items
                .iter()
                .filter_map(|item| {
                    let source = item.image.as_ref()?;
                    let image = load_cached_toolbar_image(&mut self.image_cache, source)?;
                    Some((item, image))
                })
                .collect()
        } else {
            Vec::new()
        };

        let modifier_policy = Rc::clone(&self.modifier_policy);
        let entry = slot.get_or_insert_with(|| {
            let tb_ident = NSString::from_str(&format!("neomacs-toolbar-{frame_id:x}"));
            let toolbar = NeomacsToolbar::new(mtm, &tb_ident);
            let delegate = NeomacsToolBarDelegate::new(mtm, frame_id, input_tx, modifier_policy);
            toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
            #[allow(deprecated)]
            toolbar.setSizeMode(NSToolbarSizeMode::Small);
            toolbar.setAllowsUserCustomization(false);
            toolbar.setAutosavesConfiguration(false);
            toolbar.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            WindowToolBarState {
                toolbar,
                delegate,
                active_identifiers: Vec::new(),
                last_snapshot: snapshot.clone(),
                attached: false,
            }
        });

        if !should_show {
            entry.delegate.ivars().identifiers.borrow_mut().clear();
            entry.active_identifiers.clear();
            while !entry.toolbar.items().is_empty() {
                entry.toolbar.removeItemAtIndex(0);
            }
            if entry.attached || native.toolbar().is_some() {
                entry.toolbar.setVisible(false);
                native.setToolbar(None);
                entry.attached = false;
            }
            entry.last_snapshot = snapshot;
            return;
        }

        // Reuse existing `NeomacsToolBarItem` instances by stable per-key
        // identifier (matching GNU `EmacsToolbar`, `src/nsmenu.m:1330-1358`) so
        // enable/selected/label/tooltip changes update items in place without
        // tearing down and rebuilding the toolbar.
        let mut seen_keys: HashMap<&str, usize> = HashMap::with_capacity(decoded_items.len());
        let mut new_ident_strings: Vec<String> = Vec::with_capacity(decoded_items.len());
        let mut new_ident_ns: Vec<Retained<NSString>> = Vec::with_capacity(decoded_items.len());
        let mut pending_updates: Vec<(
            Retained<NeomacsToolBarItem>,
            bool,
            &NativeToolBarItem,
            &Retained<NSImage>,
        )> = Vec::with_capacity(decoded_items.len());

        for (item, ns_image) in &decoded_items {
            let occurrence = seen_keys.entry(item.key.as_str()).or_insert(0);
            let ident_str = if *occurrence == 0 {
                format!("neomacs-tb-{}", item.key)
            } else {
                format!("neomacs-tb-{}#{}", item.key, *occurrence)
            };
            *occurrence += 1;
            let ident_ns = NSString::from_str(&ident_str);

            let existing = entry
                .delegate
                .ivars()
                .items
                .borrow()
                .get(&ident_str)
                .cloned();
            let (tb_item, newly_created) = match existing {
                Some(existing) => (existing, false),
                None => {
                    let created = NeomacsToolBarItem::new(
                        mtm,
                        &ident_ns,
                        snapshot.generation,
                        frame_id,
                        item,
                    );
                    entry
                        .delegate
                        .ivars()
                        .items
                        .borrow_mut()
                        .insert(ident_str.clone(), created.clone());
                    (created, true)
                }
            };
            pending_updates.push((tb_item, newly_created, item, ns_image));
            new_ident_strings.push(ident_str);
            new_ident_ns.push(ident_ns);
        }
        // Drop cached items no longer present in the active toolbar so
        // removed buttons do not retain stale NSImage/ivars indefinitely.
        entry
            .delegate
            .ivars()
            .items
            .borrow_mut()
            .retain(|k, _| new_ident_strings.iter().any(|active| active == k));

        // Apply AppKit setters strictly outside any `RefCell` borrow so an
        // AppKit delegate re-entry during a setter can never panic.
        for (tb_item, newly_created, item, ns_image) in pending_updates {
            if newly_created {
                // SAFETY: `delegate` is retained by `WindowToolBarState`
                // for the lifetime of the toolbar and implements
                // `neomacsToolBarAction:`.
                unsafe {
                    tb_item.setTarget(Some(entry.delegate.as_ref()));
                    tb_item.setAction(Some(sel!(neomacsToolBarAction:)));
                }
            }
            tb_item.update_in_place(snapshot.generation, frame_id, item, Some(ns_image));
        }

        *entry.delegate.ivars().identifiers.borrow_mut() = new_ident_ns.clone();

        let freshly_attached = !entry.attached || native.toolbar().is_none();
        if freshly_attached {
            native.setToolbar(Some(&entry.toolbar));
            entry.attached = true;
            // Wire macOS toolbar toggle button (if present on this OS/window style)
            // to send `ns-toggle-toolbar`, matching GNU `src/nsterm.m:9864-9868`.
            if let Some(toggle_btn) = native.standardWindowButton(NSWindowButton::ToolbarButton) {
                unsafe {
                    toggle_btn.setTarget(Some(entry.delegate.as_ref()));
                    toggle_btn.setAction(Some(sel!(neomacsToggleToolBar:)));
                }
            }
        }

        let layout_changed = freshly_attached || entry.active_identifiers != new_ident_strings;
        if layout_changed {
            while !entry.toolbar.items().is_empty() {
                entry.toolbar.removeItemAtIndex(0);
            }
            for (idx, ident) in new_ident_ns.iter().enumerate() {
                entry
                    .toolbar
                    .insertItemWithItemIdentifier_atIndex(ident, idx as isize);
            }
            entry.active_identifiers = new_ident_strings;
        }
        // Re-apply explicit enablement so AppKit never overrides `:enable nil`.
        for raw_item in entry.toolbar.items() {
            if let Some(stamped) = raw_item.downcast_ref::<NeomacsToolBarItem>() {
                stamped.setEnabled(stamped.ivars().enabled_flag.get());
            }
        }
        entry.toolbar.setVisible(true);
        entry.last_snapshot = snapshot;
    }

    #[cfg(not(feature = "gui-test-control"))]
    pub(super) fn drain_test_commands(&mut self) -> Vec<()> {
        Vec::new()
    }

    #[cfg(feature = "gui-test-control")]
    pub(super) fn drain_test_commands(&mut self) -> Vec<ToolBarTestControlCommand> {
        let Some(ctl) = self.test_control.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Ok(cmd) = ctl.rx.try_recv() {
            out.push(cmd);
        }
        out
    }
}

fn native_window_from_winit(
    window: &dyn Window,
    _mtm: MainThreadMarker,
) -> Option<Retained<NSWindow>> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: the borrowed winit handle guarantees a live `NSView` on the main thread.
    let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
    view.window()
}

/// Measure `(title_bar_height, tool_bar_height)` in logical macOS points from
/// an `NSWindow`, matching GNU `FRAME_NS_TITLEBAR_HEIGHT` and
/// `FRAME_TOOLBAR_HEIGHT` (`src/nsterm.h:1062-1078`).
///
/// When `total_top_inset` is supplied from winit's `window.safe_area().top`
/// (in logical points), we derive `tool_bar_height = total_top_inset - title_bar_h`
/// rather than reading `window.frame().height - window.contentLayoutRect().height`,
/// avoiding transient mid-zoom AppKit races where `frame` has already updated
/// to the maximized height while `contentLayoutRect` is still at the old size.
pub(super) fn measure_window_chrome_heights(
    window: &dyn Window,
    decorated: bool,
    total_top_inset: Option<u32>,
) -> (u32, u32) {
    if !decorated {
        return (0, 0);
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return (0, 0);
    };
    let Some(native) = native_window_from_winit(window, mtm) else {
        return (0, 0);
    };
    measure_native_window_chrome_heights(&native, mtm, total_top_inset)
}

fn measure_native_window_chrome_heights(
    native: &NSWindow,
    mtm: MainThreadMarker,
    total_top_inset: Option<u32>,
) -> (u32, u32) {
    let style_mask = native.styleMask();
    if style_mask.contains(NSWindowStyleMask::FullScreen)
        || !style_mask.contains(NSWindowStyleMask::Titled)
    {
        return (0, 0);
    }
    let frame_rect = native.frame();
    let total_top = total_top_inset.unwrap_or_else(|| {
        let layout_rect = native.contentLayoutRect();
        (frame_rect.size.height - layout_rect.size.height)
            .round()
            .max(0.0) as u32
    });
    // Mask to the standard public titled window bits so `FullSizeContentView`
    // and any macOS 15+ zoomed/tiled internal `NSWindowStyleMask` flags never
    // perturb `+contentRectForFrameRect:styleMask:`.
    let title_only_mask = style_mask
        & (NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable);
    let title_only_content =
        NSWindow::contentRectForFrameRect_styleMask(frame_rect, title_only_mask, mtm);
    let title_bar_h = (frame_rect.size.height - title_only_content.size.height)
        .round()
        .max(0.0) as u32;
    let toolbar_visible = native.toolbar().is_some_and(|toolbar| toolbar.isVisible());
    if toolbar_visible {
        let title_clamped = title_bar_h.min(total_top);
        let tool_bar_h = total_top.saturating_sub(title_clamped);
        (title_clamped, tool_bar_h)
    } else {
        (total_top, 0)
    }
}

fn load_cached_toolbar_image(
    cache: &mut HashMap<ToolBarImageSource, Option<Retained<NSImage>>>,
    source: &ToolBarImageSource,
) -> Option<Retained<NSImage>> {
    if let Some(cached) = cache.get(source) {
        return cached.clone();
    }
    let decoded = decode_toolbar_image_to_nsimage(source);
    if decoded.is_none() {
        tracing::debug!(?source, "macOS toolbar could not prepare image for display");
    }
    cache.insert(source.clone(), decoded.clone());
    decoded
}

/// Decode a toolbar icon into an `NSImage`.
///
/// Matches GNU `src/nsmenu.m:1168-1180`: GNU NS always passes the single
/// icon image to `NSToolbarItem` ("NS toolbar auto-computes disabled and
/// selected images") and draws no custom selected tint.
fn decode_toolbar_image_to_nsimage(source: &ToolBarImageSource) -> Option<Retained<NSImage>> {
    let (width, height, rgba_premul) = decode_toolbar_source_premul_rgba(source)?;
    if width == 0 || height == 0 {
        return None;
    }
    nsimage_from_premul_rgba(width, height, &rgba_premul)
}

fn decode_toolbar_source_premul_rgba(source: &ToolBarImageSource) -> Option<(u32, u32, Vec<u8>)> {
    let path_str = match source {
        ToolBarImageSource::ThemedVector { path } | ToolBarImageSource::GnuRaster { path } => path,
    };
    let path = Path::new(path_str);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if matches!(source, ToolBarImageSource::ThemedVector { .. }) || ext == "svg" || ext == "svgz" {
        let data = std::fs::read(path).ok()?;
        return decode_svg_premul_rgba(&data, TOOLBAR_ICON_RASTER_PX);
    }
    if ext == "xpm" {
        let (w, h, rgba) = neomacs_renderer_wgpu::xpm::decode_xpm_file(path, [217, 217, 217])?;
        return Some((w, h, straight_to_premul_rgba(rgba)));
    }
    if ext == "xbm" {
        let (w, h, rgba) =
            neomacs_renderer_wgpu::xbm::decode_xbm_file(path, [32, 32, 32, 255], [0, 0, 0, 0])?;
        return Some((w, h, straight_to_premul_rgba(rgba)));
    }
    let data = std::fs::read(path).ok()?;
    let dyn_img = image::load_from_memory(&data).ok()?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, straight_to_premul_rgba(rgba.into_raw())))
}

fn decode_svg_premul_rgba(data: &[u8], target_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(data, &opts).ok()?;
    let svg_size = tree.size();
    let svg_w = svg_size.width();
    let svg_h = svg_size.height();
    if svg_w <= 0.0 || svg_h <= 0.0 || target_px == 0 {
        return None;
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(target_px, target_px)?;
    let scale = (target_px as f32 / svg_w).min(target_px as f32 / svg_h);
    let tx = (target_px as f32 - svg_w * scale) * 0.5;
    let ty = (target_px as f32 - svg_h * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some((target_px, target_px, pixmap.take()))
}

fn straight_to_premul_rgba(mut rgba: Vec<u8>) -> Vec<u8> {
    for px in rgba.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
        }
    }
    rgba
}

fn nsimage_from_premul_rgba(
    width: u32,
    height: u32,
    rgba_premul: &[u8],
) -> Option<Retained<NSImage>> {
    let expected_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba_premul.len() != expected_len {
        return None;
    }
    let bytes_per_row = (width as isize).checked_mul(4)?;
    // SAFETY: passing `null_mut()` for `planes` asks AppKit to allocate and own
    // the backing bitmap buffer of `bytes_per_row * height` bytes, which we then
    // populate via `bitmapData()` before wrapping in `NSImage`.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            NSBitmapFormat::empty(),
            bytes_per_row,
            32,
        )?
    };
    let dst = rep.bitmapData();
    if dst.is_null() {
        return None;
    }
    // SAFETY: `rep` owns a writable buffer of `bytes_per_row * height == expected_len` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(rgba_premul.as_ptr(), dst, expected_len);
    }
    let point_size = CGSize::new(TOOLBAR_ICON_POINT_SIZE, TOOLBAR_ICON_POINT_SIZE);
    rep.setSize(point_size);
    let image = NSImage::initWithSize(NSImage::alloc(), point_size);
    image.addRepresentation(&rep);
    Some(image)
}

// ============================================================================
// Opt-in in-process test driver (`cfg(feature = "gui-test-control")`)
// ============================================================================

#[cfg(feature = "gui-test-control")]
struct ToolBarTestControlState {
    rx: Receiver<ToolBarTestControlCommand>,
    stop: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(feature = "gui-test-control")]
impl Drop for ToolBarTestControlState {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
    }
}

#[cfg(feature = "gui-test-control")]
pub(super) struct ToolBarTestControlCommand {
    line: String,
    resp_path: PathBuf,
}

#[cfg(feature = "gui-test-control")]
fn start_test_control_watcher(proxy: EventLoopProxy) -> Option<ToolBarTestControlState> {
    let dir = std::env::var_os("NEOMACS_MACOS_TOOLBAR_TEST_CONTROL")?;
    if dir.is_empty() {
        return None;
    }
    let dir = PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let (tx, rx) = crossbeam_channel::unbounded();
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let stop_worker = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("macos-toolbar-test-ctl".to_string())
        .spawn(move || {
            let cmd_path = dir.join("cmd");
            let resp_path = dir.join("resp");
            let (lock, cvar) = &*stop_worker;
            let mut stopped = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            while !*stopped {
                if let Ok(contents) = std::fs::read_to_string(&cmd_path) {
                    let _ = std::fs::remove_file(&cmd_path);
                    let line = contents.trim().to_string();
                    if !line.is_empty() {
                        if tx
                            .send(ToolBarTestControlCommand {
                                line,
                                resp_path: resp_path.clone(),
                            })
                            .is_err()
                        {
                            break;
                        }
                        proxy.wake_up();
                    }
                }
                match cvar.wait_timeout(stopped, std::time::Duration::from_millis(10)) {
                    Ok((guard, _)) => stopped = guard,
                    Err(_) => break,
                }
            }
        })
        .ok()?;
    Some(ToolBarTestControlState { rx, stop })
}

#[cfg(feature = "gui-test-control")]
pub(super) fn service_test_control(
    frame_windows: &mut super::frame_windows::GuiFrameWindowManager,
) {
    let cmds = frame_windows.macos_tool_bar.drain_test_commands();
    if cmds.is_empty() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    for cmd in cmds {
        let reply = execute_test_control_command(mtm, frame_windows, &cmd.line);
        let tmp = cmd.resp_path.with_extension("tmp");
        if std::fs::write(&tmp, &reply).is_ok() {
            let _ = neomacs_atomic_publish::publish_staged_path(&tmp, &cmd.resp_path);
        }
    }
}

#[cfg(not(feature = "gui-test-control"))]
pub(super) fn service_test_control(
    _frame_windows: &mut super::frame_windows::GuiFrameWindowManager,
) {
}

#[cfg(feature = "gui-test-control")]
fn resolve_window_for_test<'a>(
    frame_windows: &'a super::frame_windows::GuiFrameWindowManager,
    frame_id: u64,
) -> Option<(u64, &'a super::frame_windows::GuiFrameNativeWindowState)> {
    if frame_id == 0 {
        let primary = frame_windows.primary_window()?;
        return Some((primary.render.emacs_frame_id, primary.lifecycle.native()?));
    }
    if let Some(ws) = frame_windows.get(frame_id) {
        return Some((ws.render.emacs_frame_id, ws.lifecycle.native()?));
    }
    if frame_windows.is_primary_frame_id(frame_id)
        && let Some(primary) = frame_windows.primary_window()
    {
        return Some((primary.render.emacs_frame_id, primary.lifecycle.native()?));
    }
    None
}

#[cfg(feature = "gui-test-control")]
fn parse_test_modifier_flags(spec: &str) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    for part in spec.split('+') {
        match part {
            "shift" | "S" => flags |= NSEventModifierFlags::Shift,
            "ctrl" | "control" | "C" => flags |= NSEventModifierFlags::Control,
            "lctrl" | "left-control" => {
                flags |= NSEventModifierFlags::Control
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_LEFT_CTL_MASK);
            }
            "rctrl" | "right-control" => {
                flags |= NSEventModifierFlags::Control
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_CTL_MASK);
            }
            "meta" | "option" | "alt" | "M" => flags |= NSEventModifierFlags::Option,
            "lopt" | "left-option" => {
                flags |= NSEventModifierFlags::Option
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_LEFT_ALT_MASK);
            }
            "ropt" | "right-option" => {
                flags |= NSEventModifierFlags::Option
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_ALT_MASK);
            }
            "super" | "command" | "cmd" | "s" => flags |= NSEventModifierFlags::Command,
            "lcmd" | "left-command" => {
                flags |= NSEventModifierFlags::Command
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_LEFT_CMD_MASK);
            }
            "rcmd" | "right-command" => {
                flags |= NSEventModifierFlags::Command
                    | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_CMD_MASK);
            }
            "fn" | "function" => flags |= NSEventModifierFlags::Function,
            "hyper" | "help" | "H" => flags |= NSEventModifierFlags::Help,
            _ => {}
        }
    }
    flags
}

#[cfg(feature = "gui-test-control")]
fn execute_test_control_command(
    mtm: MainThreadMarker,
    frame_windows: &super::frame_windows::GuiFrameWindowManager,
    line: &str,
) -> String {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let Some((&verb, rest)) = parts.split_first() else {
        return "ERR empty".to_string();
    };
    match verb {
        "list_frames" => {
            let mut ids: Vec<u64> = frame_windows
                .windows
                .values()
                .map(|ws| ws.render.emacs_frame_id)
                .filter(|&id| id != 0)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            format!(
                "FRAMES {}",
                ids.iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
        "inspect" => {
            let requested_fid = rest
                .first()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let Some((fid, native_state)) = resolve_window_for_test(frame_windows, requested_fid)
            else {
                return format!("ERR no-window {requested_fid}");
            };
            let Some(native) = native_window_from_winit(native_state.window.as_ref(), mtm) else {
                return format!("ERR no-nswindow {fid}");
            };
            let inspected = inspect_live_toolbar(mtm, fid, &native);
            format_inspect_frame(&inspected)
        }
        "click" | "click_raw" | "click_mod" => {
            let min_args = if verb == "click_mod" { 3 } else { 2 };
            if rest.len() < min_args {
                return format!("ERR usage: {verb} <frame_id> <key> [mods]");
            }
            let Ok(requested_fid) = rest[0].parse::<u64>() else {
                return format!("ERR bad-frame-id {}", rest[0]);
            };
            let key = rest[1];
            let mod_override = if verb == "click_mod" {
                Some(parse_test_modifier_flags(rest[2]))
            } else {
                None
            };
            let Some((fid, native_state)) = resolve_window_for_test(frame_windows, requested_fid)
            else {
                return format!("ERR no-window {requested_fid}");
            };
            let Some(native) = native_window_from_winit(native_state.window.as_ref(), mtm) else {
                return format!("ERR no-nswindow {fid}");
            };
            let Some(toolbar) = native.toolbar() else {
                return format!("ERR no-toolbar {fid}");
            };
            for raw_item in toolbar.items() {
                if let Some(stamped) = raw_item.downcast_ref::<NeomacsToolBarItem>()
                    && stamped.ivars().key.borrow().as_str() == key
                {
                    // Run AppKit item validation first so tests prove `validate`
                    // never re-enables `:enable nil` items.
                    stamped.validate();
                    if verb != "click_raw" && !stamped.isEnabled() {
                        return format!("DISABLED {fid} {key}");
                    }
                    let Some(target) = stamped.target() else {
                        return format!("ERR no-target {fid} {key}");
                    };
                    if let Some(flags) = mod_override
                        && let Some(tb_state) = native_state.macos_tool_bar.as_ref()
                    {
                        tb_state
                            .delegate
                            .ivars()
                            .test_modifier_override
                            .set(Some(flags));
                    }
                    let item_as_super: &NSToolbarItem = stamped;
                    // SAFETY: `target` is `NeomacsToolBarDelegate` responding to
                    // `neomacsToolBarAction:`.
                    let _: () = unsafe { msg_send![&*target, neomacsToolBarAction: item_as_super] };
                    return format!(
                        "OK clicked {fid} {key} gen={} item_id={} enabled={} ident={}",
                        stamped.ivars().generation.get(),
                        stamped.ivars().item_id.get(),
                        stamped.isEnabled(),
                        stamped.itemIdentifier(),
                    );
                }
            }
            format!("ERR not-found {fid} {key}")
        }
        "click_stale" => {
            if rest.len() < 3 {
                return "ERR usage: click_stale <frame_id> <generation> <item_id>".to_string();
            }
            let Ok(fid) = rest[0].parse::<u64>() else {
                return format!("ERR bad-frame-id {}", rest[0]);
            };
            let Ok(generation) = rest[1].parse::<u64>() else {
                return format!("ERR bad-gen {}", rest[1]);
            };
            let Ok(item_id) = rest[2].parse::<u32>() else {
                return format!("ERR bad-item-id {}", rest[2]);
            };
            let delegate = resolve_window_for_test(frame_windows, fid)
                .and_then(|(_, native_state)| native_state.macos_tool_bar.as_ref())
                .map(|entry| entry.delegate.clone());
            let Some(delegate) = delegate else {
                return format!("ERR no-delegate {fid}");
            };
            let ident = NSString::from_str("stale-probe");
            let fake_item = NeomacsToolBarItem::new(
                mtm,
                &ident,
                generation,
                fid,
                &NativeToolBarItem {
                    item_id,
                    key: "stale".to_string(),
                    label: "Stale".to_string(),
                    help: String::new(),
                    image: None,
                    enabled: true,
                    selected: false,
                    item_type: ToolBarItemType::Button,
                },
            );
            fake_item.setEnabled(true);
            let item_as_super: &NSToolbarItem = &fake_item;
            // SAFETY: `delegate` implements `neomacsToolBarAction:`.
            let _: () = unsafe { msg_send![&*delegate, neomacsToolBarAction: item_as_super] };
            format!("OK stale-dispatched {fid} gen={generation} item_id={item_id}")
        }
        "toggle_toolbar" => {
            let requested_fid = rest
                .first()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let Some((fid, native_state)) = resolve_window_for_test(frame_windows, requested_fid)
            else {
                return format!("ERR no-window {requested_fid}");
            };
            let Some(delegate) = native_state
                .macos_tool_bar
                .as_ref()
                .map(|entry| entry.delegate.clone())
            else {
                return format!("ERR no-delegate {fid}");
            };
            let nil_sender: Option<&AnyObject> = None;
            // SAFETY: `delegate` implements `neomacsToggleToolBar:`.
            let _: () = unsafe { msg_send![&*delegate, neomacsToggleToolBar: nil_sender] };
            format!("OK toggled {fid}")
        }
        other => format!("ERR unknown-cmd {other}"),
    }
}

#[cfg(feature = "gui-test-control")]
fn inspect_live_toolbar(
    mtm: MainThreadMarker,
    frame_id: u64,
    native: &NSWindow,
) -> NativeToolBarInspectFrame {
    let (title_bar_height, toolbar_height) =
        measure_native_window_chrome_heights(native, mtm, None);
    let Some(toolbar) = native.toolbar() else {
        return NativeToolBarInspectFrame {
            frame_id,
            attached: false,
            visible: false,
            generation: 0,
            title_bar_height,
            toolbar_height,
            items: Vec::new(),
        };
    };
    let visible = toolbar.isVisible();
    let mut generation = 0u64;
    let mut items = Vec::new();
    for raw_item in toolbar.items() {
        if let Some(stamped) = raw_item.downcast_ref::<NeomacsToolBarItem>() {
            stamped.validate();
            let ivars = stamped.ivars();
            let item_gen = ivars.generation.get();
            if generation == 0 {
                generation = item_gen;
            }
            items.push(NativeToolBarInspectItem {
                item_id: ivars.item_id.get(),
                key: ivars.key.borrow().clone(),
                label: stamped.label().to_string(),
                tooltip: stamped.toolTip().map(|s| s.to_string()).unwrap_or_default(),
                enabled: stamped.isEnabled(),
                selected: ivars.selected.get(),
                is_toggle: ivars.is_toggle.get(),
                has_image: stamped.image().is_some(),
                generation: item_gen,
                frame_id: ivars.frame_id.get(),
            });
        }
    }
    NativeToolBarInspectFrame {
        frame_id,
        attached: true,
        visible,
        generation,
        title_bar_height,
        toolbar_height,
        items,
    }
}

#[cfg(feature = "gui-test-control")]
fn format_inspect_frame(frame: &NativeToolBarInspectFrame) -> String {
    let mut out = format!(
        "FRAME id={} attached={} visible={} gen={} title_h={} tb_h={} count={}\n",
        frame.frame_id,
        frame.attached,
        frame.visible,
        frame.generation,
        frame.title_bar_height,
        frame.toolbar_height,
        frame.items.len()
    );
    for item in &frame.items {
        let esc = |s: &str| s.replace('\t', " ").replace('\n', " ");
        out.push_str(&format!(
            "ITEM\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            item.item_id,
            esc(&item.key),
            esc(&item.label),
            esc(&item.tooltip),
            item.enabled,
            item.selected,
            item.is_toggle,
            item.has_image,
            item.generation,
            item.frame_id,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::{ModifierAssignment, ModifierPolicyParts, SideAssignment};

    #[test]
    fn cook_ns_event_modifier_flags_distinguishes_left_right_and_function() {
        let policy = ModifierPolicy::from(ModifierPolicyParts {
            command_left: ModifierAssignment::uniform(Some(EmacsModifierKey::Super)),
            command_right: SideAssignment::Explicit(ModifierAssignment::uniform(Some(
                EmacsModifierKey::Meta,
            ))),
            option_left: ModifierAssignment::uniform(Some(EmacsModifierKey::Meta)),
            option_right: SideAssignment::Explicit(ModifierAssignment::uniform(Some(
                EmacsModifierKey::Alt,
            ))),
            ctrl_left: ModifierAssignment::uniform(Some(EmacsModifierKey::Ctrl)),
            ctrl_right: SideAssignment::Explicit(ModifierAssignment::uniform(Some(
                EmacsModifierKey::Hyper,
            ))),
            function: ModifierAssignment {
                ordinary: Some(EmacsModifierKey::Super),
                function: Some(EmacsModifierKey::Alt),
                mouse: Some(EmacsModifierKey::Hyper),
            },
        });

        let lcmd = NSEventModifierFlags::Command
            | NSEventModifierFlags::from_bits_retain(NS_DEVICE_LEFT_CMD_MASK);
        let rcmd = NSEventModifierFlags::Command
            | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_CMD_MASK);
        let both_cmd = lcmd | rcmd;
        let unknown_cmd = NSEventModifierFlags::Command;

        assert_eq!(
            cook_ns_event_modifier_flags(lcmd, &policy),
            TransportModifierBit::Super.mask()
        );
        assert_eq!(
            cook_ns_event_modifier_flags(rcmd, &policy),
            TransportModifierBit::Meta.mask()
        );
        assert_eq!(
            cook_ns_event_modifier_flags(both_cmd, &policy),
            TransportModifierBit::Super.mask() | TransportModifierBit::Meta.mask()
        );
        assert_eq!(
            cook_ns_event_modifier_flags(unknown_cmd, &policy),
            TransportModifierBit::Super.mask(),
            "undifferentiated side falls back to left setting (nsterm.m:387-391)"
        );

        let ropt = NSEventModifierFlags::Option
            | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_ALT_MASK);
        assert_eq!(
            cook_ns_event_modifier_flags(ropt, &policy),
            TransportModifierBit::Alt.mask()
        );

        let rctrl = NSEventModifierFlags::Control
            | NSEventModifierFlags::from_bits_retain(NS_DEVICE_RIGHT_CTL_MASK);
        assert_eq!(
            cook_ns_event_modifier_flags(rctrl, &policy),
            TransportModifierBit::Hyper.mask()
        );

        // Function uses the `:mouse` slot of `ns-function-modifier` for toolbar clicks.
        assert_eq!(
            cook_ns_event_modifier_flags(NSEventModifierFlags::Function, &policy),
            TransportModifierBit::Hyper.mask()
        );
        assert_eq!(
            cook_ns_event_modifier_flags(
                NSEventModifierFlags::Function,
                &ModifierPolicy::gnu_ns_default()
            ),
            0
        );
        assert_eq!(
            cook_ns_event_modifier_flags(
                NSEventModifierFlags::Help,
                &ModifierPolicy::gnu_ns_default()
            ),
            NEOMACS_HYPER_MASK
        );
    }
}
