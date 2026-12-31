//! Native macOS global screen menu bar (`[NSApp setMainMenu:]`, GNU `nsmenu.m`).
//!
//! Runs strictly on the AppKit/winit OS main thread. Preserves the macOS
//! Application menu at index 0 (whose Quit item is owned by
//! `macos_quit_redirect.rs`), populates Emacs top-level panes at indices `1..N`,
//! lazily refreshes submenu trees via `-[NSMenuDelegate menuNeedsUpdate:]`
//! against the Main evaluator thread (bounded timeout, zero Lisp off Main), and
//! routes `[NSMenuItem]` actions back through `InputEvent::NativeMenuBarSelection`.

#[cfg(feature = "gui-test-control")]
use super::macos_menu_bar_slots::MenuSlotFill;
use super::macos_menu_bar_slots::{
    DeepReply, MenuBarSlotState, MenuBarSyncPlan, MenuIdentity, MenuTrackingSession, TrackingClose,
    wait_for_deep_fill,
};
use crate::clipboard::ClipboardSender;
use crate::thread_comm::{ClipboardCommand, InputEvent, RenderCommand};
use crossbeam_channel::{Receiver, Sender};
use neomacs_display_protocol::menu::{
    MenuBarGeneration, MenuCheckState, NativeMenuBarItem, NativeMenuBarItemKind,
    NativeMenuBarSnapshot,
};
use neovm_display_identity::FrameId;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuDelegate,
    NSMenuItem,
};
#[cfg(feature = "gui-test-control")]
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, ns_string};
#[cfg(feature = "gui-test-control")]
use objc2_foundation::{NSRunLoop, NSTimer};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;
use winit::event_loop::EventLoopProxy;

#[cfg(feature = "gui-test-control")]
use neomacs_display_protocol::menu::{NativeMenuBarInspectItem, NativeMenuBarInspectPane};
#[cfg(feature = "gui-test-control")]
use std::path::PathBuf;
#[cfg(feature = "gui-test-control")]
use std::sync::{Arc, Condvar, Mutex};

struct MenuItemStampIvars {
    generation: MenuBarGeneration,
    frame_id: FrameId,
    pane_key: String,
    item_id: u32,
}

define_class!(
    // SAFETY:
    // - `NSObject` is a valid superclass for an immutable `NSMenuItem.representedObject`.
    // - `NeomacsMenuItemStamp` is main-thread-only and holds only plain Rust data
    //   (zero Lisp values). `NSMenuItem` strongly retains its `representedObject`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuItemStampIvars]
    struct NeomacsMenuItemStamp;

    // SAFETY: `NSObject` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsMenuItemStamp {}
);

impl NeomacsMenuItemStamp {
    fn new(
        mtm: MainThreadMarker,
        generation: MenuBarGeneration,
        frame_id: FrameId,
        pane_key: String,
        item_id: u32,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuItemStampIvars {
            generation,
            frame_id,
            pane_key,
            item_id,
        });
        // SAFETY: designated `NSObject` initializer after ivar setup.
        unsafe { msg_send![super(this), init] }
    }
}

struct MenuBarDelegateIvars {
    input_tx: Sender<InputEvent>,
    cmd_rx: Receiver<RenderCommand>,
    shared: Rc<RefCell<MenuBarSharedState>>,
    in_menu_needs_update: Cell<bool>,
}

define_class!(
    // SAFETY:
    // - `NSObject` is a valid superclass for an AppKit `NSMenuDelegate` / target.
    // - `NeomacsMenuBarDelegate` is main-thread-only and has no drop side effects.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuBarDelegateIvars]
    struct NeomacsMenuBarDelegate;

    // SAFETY: `NSObject` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsMenuBarDelegate {}

    // SAFETY: `menuNeedsUpdate:` matches AppKit's `NSMenuDelegate` selector and
    // runs strictly on the AppKit main thread.
    unsafe impl NSMenuDelegate for NeomacsMenuBarDelegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            handle_menu_needs_update(self, menu);
        }

        // SAFETY: both match AppKit's optional `NSMenuDelegate` selectors and
        // run on the AppKit main thread.
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, menu: &NSMenu) {
            handle_menu_will_open(self, menu);
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, menu: &NSMenu) {
            handle_menu_did_close(self, menu);
        }
    }

    impl NeomacsMenuBarDelegate {
        #[unsafe(method(neomacsMenuAction:))]
        fn menu_action(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else {
                return;
            };
            // Every actionable `NSMenuItem` carries its build-time stamp in
            // `representedObject`. An unstamped or foreign item is rejected —
            // never fall back to `state.generation`, which would let a stale
            // item from another pane run the wrong command.
            let Some(obj) = item.representedObject() else {
                tracing::debug!("macOS menu bar rejected unstamped NSMenuItem click");
                return;
            };
            let Ok(stamp) = obj.downcast::<NeomacsMenuItemStamp>() else {
                tracing::debug!("macOS menu bar rejected foreign representedObject click");
                return;
            };
            let ivars = stamp.ivars();
            if ivars.generation.is_zero() || ivars.item_id == 0 {
                return;
            }
            // Blocking send matches `RenderComms::send_input`: never silently
            // drop a user's menu click when the input channel is momentarily full.
            if let Err(err) = self.ivars().input_tx.send(
                InputEvent::NativeMenuBarSelection {
                    generation: ivars.generation,
                    frame_id: ivars.frame_id,
                    pane_key: ivars.pane_key.clone(),
                    item_id: ivars.item_id,
                },
            ) {
                tracing::warn!(
                    "macOS menu bar selection dropped because input channel disconnected: {:?}",
                    err.0
                );
            }
        }
    }
);

impl NeomacsMenuBarDelegate {
    fn new(
        mtm: MainThreadMarker,
        input_tx: Sender<InputEvent>,
        cmd_rx: Receiver<RenderCommand>,
        shared: Rc<RefCell<MenuBarSharedState>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuBarDelegateIvars {
            input_tx,
            cmd_rx,
            shared,
            in_menu_needs_update: Cell::new(false),
        });
        // SAFETY: designated `NSObject` initializer after ivar setup.
        unsafe { msg_send![super(this), init] }
    }
}

/// Runs the N2 measurement (GH #983) as a run loop callout of its own, the
/// way a menu the user opens is tracked: never inside a winit event handler,
/// whose re-entrancy guard panics when a wake-up arrives during the nested
/// tracking loop. Test control only.
#[cfg(feature = "gui-test-control")]
struct TrackingProbeIvars {
    delegate: Retained<NeomacsMenuBarDelegate>,
    pane_title: String,
    item_label: String,
    seconds: u64,
    /// The observed "a recompute was held" hand-off runs once.
    hold_handled: std::cell::Cell<bool>,
}

#[cfg(feature = "gui-test-control")]
define_class!(
    // SAFETY:
    // - `NSObject` is a valid superclass for a two-method target.
    // - `NeomacsMenuTrackingProbe` is main-thread-only; its ivars are created
    //   once and dropped with the object, on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrackingProbeIvars]
    struct NeomacsMenuTrackingProbe;

    // SAFETY: `NSObject` implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for NeomacsMenuTrackingProbe {}

    impl NeomacsMenuTrackingProbe {
        /// The callout: it opens the pane's menu and reports what happened.
        #[unsafe(method(run))]
        fn run(&self) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            track_debug("probe callout");
            run_tracking_probe(mtm, self);
        }

        /// The observed hand-off (GH #983 F3/R3-B1). Once a recompute was
        /// held for the open menu, the user slides to a sibling heading: its
        /// submenu asks for a deep fill while the recompute waits. Then the
        /// tracking ends, so the superseded plan is handed over and must be
        /// dropped. Runs in `NSEventTrackingRunLoopMode`.
        #[unsafe(method(holdTick:))]
        fn hold_tick(&self, _timer: &NSTimer) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let ivars = self.ivars();
            if ivars.hold_handled.get() {
                return;
            }
            let shared = ivars.delegate.ivars().shared.clone();
            if !shared.borrow().plan_held {
                return;
            }
            ivars.hold_handled.set(true);
            if let Some(dir) = std::env::var_os("NEOMACS_MACOS_MENU_TEST_CONTROL") {
                let _ = std::fs::write(PathBuf::from(dir).join("plan-held"), "held");
            }
            track_debug("plan held observed");
            // The user slid to a sibling heading: its submenu asks for a deep
            // fill while the recompute is still waiting in the session.
            if let Some(main) = NSApplication::sharedApplication(mtm).mainMenu() {
                for idx in 1..main.numberOfItems() {
                    let Some(item) = main.itemAtIndex(idx) else {
                        continue;
                    };
                    if item.title().to_string() == ivars.pane_title {
                        continue;
                    }
                    if let Some(submenu) = item.submenu()
                        && let Some(delegate) = submenu.delegate()
                    {
                        delegate.menuNeedsUpdate(&submenu);
                        track_debug("sibling deep fill requested");
                        break;
                    }
                }
            }
            // Ending the tracking hands the held (now superseded) plan over.
            if let Some(menu) = top_level_submenu(mtm, &ivars.pane_title) {
                menu.cancelTracking();
            }
        }

        /// The stop timer's action. Its `userInfo` is the menu being tracked.
        #[unsafe(method(stop:))]
        fn stop(&self, timer: &NSTimer) {
            track_debug("stop timer fired");
            if let Some(user_info) = timer.userInfo() {
                let object: &AnyObject = &*user_info;
                // SAFETY: the probe put the tracked `NSMenu` there.
                let menu: &NSMenu = unsafe { &*(object as *const AnyObject).cast() };
                menu.cancelTracking();
            }
        }
    }
);

/// One line in the probe's diagnostic file (`track-debug` beside the control
/// channel), so a hung menu tracking can be read about after the fact.
#[cfg(feature = "gui-test-control")]
fn track_debug(line: &str) {
    use std::io::Write as _;
    let Some(dir) = std::env::var_os("NEOMACS_MACOS_MENU_TEST_CONTROL") else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(PathBuf::from(dir).join("track-debug"))
    else {
        return;
    };
    let _ = writeln!(
        file,
        "{} {line}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    );
}

#[cfg(feature = "gui-test-control")]
impl NeomacsMenuTrackingProbe {
    fn new(
        mtm: MainThreadMarker,
        delegate: Retained<NeomacsMenuBarDelegate>,
        pane_title: String,
        item_label: String,
        seconds: u64,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackingProbeIvars {
            delegate,
            pane_title,
            item_label,
            seconds,
            hold_handled: std::cell::Cell::new(false),
        });
        // SAFETY: designated `NSObject` initializer after ivar setup.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(feature = "gui-test-control")]
struct TestControlCommand {
    cmd: String,
    reply_path: PathBuf,
}

#[cfg(feature = "gui-test-control")]
struct MenuBarTestControlState {
    rx: Receiver<TestControlCommand>,
    stop: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(feature = "gui-test-control")]
impl Drop for MenuBarTestControlState {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
    }
}

#[derive(Default)]
struct MenuBarSharedState {
    slots: MenuBarSlotState,
    clipboard: Option<ClipboardSender>,
    /// Commands received on `cmd_rx` while `menuNeedsUpdate:` waits for a deep
    /// menu refresh (it services clipboard requests only), drained in arrival
    /// order by `RenderApp::process_commands` before reading new channel items.
    deferred_commands: VecDeque<RenderCommand>,
    /// The AppKit menus being tracked, outermost first (GH #983 N2).
    tracking: MenuTrackingSession,
    /// Recompute plans that waited for an open menu, oldest first. They are
    /// applied by `RenderApp::process_commands` once the menu has closed.
    held_plans: VecDeque<MenuBarSyncPlan>,
    /// Wakes the render loop when a held plan is ready to be applied, which
    /// happens in an AppKit callback outside any winit event handler.
    wake: Option<EventLoopProxy>,
    /// How the last deep-fill wait ended (`filled`, `aborted`, `timeout`),
    /// read back by the in-process test control only.
    #[cfg(feature = "gui-test-control")]
    last_deep_reply: Option<&'static str>,
    /// Set when a recompute plan was held for an open menu (test control:
    /// the tracking probe observes this instead of a fixed tracking window).
    #[cfg(feature = "gui-test-control")]
    plan_held: bool,
}

/// Main-thread owner for the macOS native global menu bar bridge, stored on
/// `RenderApp` (zero TLS / zero statics).
///
/// AppKit menu delegates and item targets are weak references, so this owner
/// retains `NeomacsMenuBarDelegate` for the lifetime of the render loop.
/// Never hold a `RefCell` borrow on `shared` across an AppKit call because
/// AppKit can re-enter `menuNeedsUpdate:` or `neomacsMenuAction:`.
#[derive(Default)]
pub(super) struct MacosMenuBarHost {
    installed: bool,
    delegate: Option<Retained<NeomacsMenuBarDelegate>>,
    input_tx: Option<Sender<InputEvent>>,
    shared: Rc<RefCell<MenuBarSharedState>>,
    /// Optional in-process test control channel (compiled only under
    /// `cfg(test)` or `--features gui-test-control`).
    #[cfg(feature = "gui-test-control")]
    test_control: Option<MenuBarTestControlState>,
}

impl MacosMenuBarHost {
    /// Install the macOS native menu-bar bridge on the AppKit main thread.
    pub(super) fn install(
        &mut self,
        input_tx: &Sender<InputEvent>,
        cmd_rx: &Receiver<RenderCommand>,
        proxy: EventLoopProxy,
    ) {
        if self.installed {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("macOS native menu bar setup skipped: not on AppKit main thread");
            return;
        };
        let delegate = NeomacsMenuBarDelegate::new(
            mtm,
            input_tx.clone(),
            cmd_rx.clone(),
            Rc::clone(&self.shared),
        );
        #[cfg(feature = "gui-test-control")]
        let test_control = spawn_test_control_watcher(proxy.clone());
        self.shared.borrow_mut().wake = Some(proxy);
        self.delegate = Some(delegate);
        self.input_tx = Some(input_tx.clone());
        #[cfg(feature = "gui-test-control")]
        {
            self.test_control = test_control;
        }
        let pending = self.shared.borrow().slots.pending_sync_plan();
        self.installed = true;
        if let Some(plan) = pending
            && let Some(delegate) = self.delegate.clone()
        {
            sync_ns_main_menu(mtm, &delegate, &plan);
        }
    }

    /// Attach the background clipboard worker sender so `menuNeedsUpdate:` can
    /// service clipboard `:enable` queries (e.g. `Edit -> Paste`'s
    /// `gui-backend-selection-exists-p`) without deadlocking the AppKit thread.
    pub(super) fn set_clipboard_sender(&mut self, sender: ClipboardSender) {
        self.shared.borrow_mut().clipboard = Some(sender);
    }

    /// Pop the next non-clipboard `RenderCommand` deferred during a
    /// `menuNeedsUpdate:` wait so `RenderApp::process_commands` preserves FIFO
    /// ordering without re-entering `RenderApp` inside AppKit callbacks.
    pub(super) fn pop_deferred_command(&mut self) -> Option<RenderCommand> {
        self.shared.borrow_mut().deferred_commands.pop_front()
    }

    /// Apply a shallow or deep [`NativeMenuBarSnapshot`] to `[NSApp mainMenu]`.
    pub(super) fn apply_snapshot(&mut self, snapshot: NativeMenuBarSnapshot) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(plan) = self.shared.borrow_mut().slots.apply_snapshot(&snapshot) else {
            return;
        };
        self.apply_plan(mtm, plan);
    }

    /// Bring `[NSApp mainMenu]` to `plan` now, unless a menu is open.
    ///
    /// While AppKit tracks a menu the user is reading it. A recompute plan
    /// (which empties the submenus) then waits in the tracking session, the
    /// latest plan winning, and [`Self::apply_held_plans`] applies it once the
    /// outermost menu has closed. A deep fill is applied at once: it is what
    /// the user is about to see. Whenever a plan removes the displayed items,
    /// the evaluator is told their generation (GH #983 N2).
    fn apply_plan(&mut self, mtm: MainThreadMarker, plan: MenuBarSyncPlan) {
        let Some(delegate) = self.delegate.clone() else {
            return;
        };
        apply_menu_bar_plan(mtm, &delegate, &self.shared, plan);
    }

    /// Apply the recompute plans that waited for an open menu (GH #983 N2).
    /// `RenderApp::process_commands` calls this before it reads new commands.
    ///
    /// A plan stamped before the newest snapshot is dropped here: a deep fill
    /// that landed during the same session has already given the bar newer
    /// items, and applying an older recompute over it would empty every
    /// submenu while the slots still report Filled (GH #983 R3-B1). The slot
    /// state owns the comparison (`held_plan_is_current`).
    pub(super) fn apply_held_plans(&mut self) {
        let plans: Vec<MenuBarSyncPlan> = self.shared.borrow_mut().held_plans.drain(..).collect();
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        for plan in plans {
            if !self.shared.borrow().slots.held_plan_is_current(&plan) {
                tracing::debug!(
                    "macOS native menu bar: dropping a held recompute superseded by a newer snapshot"
                );
                continue;
            }
            self.apply_plan(mtm, plan);
        }
    }

    /// Service any pending in-process macOS menu test-control commands on the
    /// AppKit main thread. Compiled only under `cfg(test)` or the opt-in
    /// `gui-test-control` Cargo feature; complete no-op in production builds.
    #[cfg(not(feature = "gui-test-control"))]
    pub(super) fn service_test_control(&mut self) {}

    #[cfg(feature = "gui-test-control")]
    pub(super) fn service_test_control(&mut self) {
        let commands: Vec<TestControlCommand> = {
            let Some(ctl) = self.test_control.as_ref() else {
                return;
            };
            let mut out = Vec::new();
            while let Ok(cmd) = ctl.rx.try_recv() {
                out.push(cmd);
            }
            out
        };
        if commands.is_empty() {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        for command in commands {
            let response = self.execute_test_command(mtm, &command.cmd);
            let tmp = command.reply_path.with_extension("tmp");
            if std::fs::write(&tmp, response).is_ok() {
                let _ = neomacs_atomic_publish::publish_staged_path(&tmp, &command.reply_path);
            }
        }
    }
}

fn sync_ns_main_menu(
    mtm: MainThreadMarker,
    delegate: &NeomacsMenuBarDelegate,
    plan: &MenuBarSyncPlan,
) {
    let app = NSApplication::sharedApplication(mtm);
    let Some(main_menu) = app.mainMenu() else {
        return;
    };

    // Preserve index 0 (macOS Application menu with Quit redirect).
    let base_index: isize = if main_menu.numberOfItems() > 0 { 1 } else { 0 };

    match plan {
        MenuBarSyncPlan::Clear { .. } => {
            while main_menu.numberOfItems() > base_index {
                main_menu.removeItemAtIndex(main_menu.numberOfItems() - 1);
            }
        }
        MenuBarSyncPlan::RebuildShallow { headings, .. } => {
            let target_count = base_index + headings.len() as isize;
            while main_menu.numberOfItems() > target_count {
                main_menu.removeItemAtIndex(main_menu.numberOfItems() - 1);
            }
            for (idx, heading) in headings.iter().enumerate() {
                let slot_index = base_index + idx as isize;
                let submenu =
                    ensure_top_level_slot(mtm, delegate, &main_menu, slot_index, &heading.title);
                // Mirrors GNU `ns_update_menubar(f, false)` (`src/nsmenu.m:390, 595`):
                // every slot is cleared on shallow update (`needsUpdate = YES` / `Stale`).
                submenu.removeAllItems();
            }
        }
        MenuBarSyncPlan::Deep {
            generation,
            frame_id,
            slots,
        } => {
            // GNU `ns_update_menubar` (`src/nsmenu.m:374-416`): every Emacs
            // slot takes its title and items from the snapshot by index, and
            // slots beyond it are removed. The slot state has already decided
            // this list, so AppKit is brought to exactly it.
            let target_count = base_index + slots.len() as isize;
            while main_menu.numberOfItems() > target_count {
                main_menu.removeItemAtIndex(main_menu.numberOfItems() - 1);
            }
            for (idx, slot) in slots.iter().enumerate() {
                let slot_index = base_index + idx as isize;
                let submenu =
                    ensure_top_level_slot(mtm, delegate, &main_menu, slot_index, &slot.title);
                submenu.removeAllItems();
                populate_menu(
                    mtm,
                    &submenu,
                    delegate,
                    &slot.items,
                    *generation,
                    *frame_id,
                    &slot.key,
                );
            }
        }
    }
}

fn ensure_top_level_slot(
    mtm: MainThreadMarker,
    delegate: &NeomacsMenuBarDelegate,
    main_menu: &NSMenu,
    slot_index: isize,
    title: &str,
) -> Retained<NSMenu> {
    let title_ns = NSString::from_str(title);
    let top_item = if slot_index < main_menu.numberOfItems() {
        if let Some(item) = main_menu.itemAtIndex(slot_index) {
            item.setTitle(&title_ns);
            item
        } else {
            create_top_level_item(mtm, &title_ns, delegate, main_menu)
        }
    } else {
        create_top_level_item(mtm, &title_ns, delegate, main_menu)
    };
    match top_item.submenu() {
        Some(existing) => {
            existing.setTitle(&title_ns);
            existing.setAutoenablesItems(false);
            existing.setDelegate(Some(ProtocolObject::from_ref(delegate)));
            existing
        }
        None => {
            let menu = create_submenu(mtm, &title_ns, delegate);
            top_item.setSubmenu(Some(&menu));
            menu
        }
    }
}

fn create_top_level_item(
    mtm: MainThreadMarker,
    title: &NSString,
    delegate: &NeomacsMenuBarDelegate,
    main_menu: &NSMenu,
) -> Retained<NSMenuItem> {
    // SAFETY: `NSMenuItem::initWithTitle_action_keyEquivalent` is called on a
    // freshly allocated main-thread item with valid `NSString` references.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), title, None, ns_string!(""))
    };
    let submenu = create_submenu(mtm, title, delegate);
    item.setSubmenu(Some(&submenu));
    main_menu.addItem(&item);
    item
}

fn create_submenu(
    mtm: MainThreadMarker,
    title: &NSString,
    delegate: &NeomacsMenuBarDelegate,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(mtm.alloc(), title);
    menu.setAutoenablesItems(false);
    menu.setDelegate(Some(ProtocolObject::from_ref(delegate)));
    menu
}

fn populate_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    delegate: &NeomacsMenuBarDelegate,
    items: &[NativeMenuBarItem],
    generation: MenuBarGeneration,
    frame_id: FrameId,
    pane_key: &str,
) {
    for entry in items {
        match &entry.kind {
            NativeMenuBarItemKind::Separator => {
                let sep = NSMenuItem::separatorItem(mtm);
                menu.addItem(&sep);
            }
            NativeMenuBarItemKind::Submenu(children) => {
                let title = NSString::from_str(&entry.label);
                // SAFETY: valid main-thread `NSMenuItem` designated initializer.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        None,
                        ns_string!(""),
                    )
                };
                item.setEnabled(entry.enabled);
                if let Some(help) = &entry.help {
                    item.setToolTip(Some(&NSString::from_str(help)));
                }
                // GNU `nsmenu.m:467`: every EmacsMenu (including nested
                // submenus) installs the delegate so lazy fill works at every
                // depth (F5).
                let child_menu = create_submenu(mtm, &title, delegate);
                populate_menu(
                    mtm,
                    &child_menu,
                    delegate,
                    children,
                    generation,
                    frame_id,
                    pane_key,
                );
                item.setSubmenu(Some(&child_menu));
                menu.addItem(&item);
            }
            NativeMenuBarItemKind::Action => {
                let display_title = match &entry.shortcut {
                    Some(shortcut) if !shortcut.is_empty() => {
                        format!("{}\t{}", entry.label, shortcut)
                    }
                    _ => entry.label.clone(),
                };
                let title = NSString::from_str(&display_title);
                let selector = (entry.id != 0).then_some(sel!(neomacsMenuAction:));
                // SAFETY: valid main-thread `NSMenuItem` designated initializer.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        selector,
                        ns_string!(""),
                    )
                };
                if entry.id != 0 {
                    let stamp = NeomacsMenuItemStamp::new(
                        mtm,
                        generation,
                        frame_id,
                        pane_key.to_owned(),
                        entry.id,
                    );
                    let stamp_obj: Retained<AnyObject> = stamp.into();
                    // SAFETY: `delegate` is retained by `MacosMenuBarHost` on
                    // `RenderApp` for the lifetime of the menu items;
                    // `NSMenuItem` strongly retains its `representedObject`.
                    unsafe {
                        item.setTarget(Some(delegate));
                        item.setRepresentedObject(Some(&stamp_obj));
                    }
                    item.setTag(entry.id as isize);
                }
                item.setEnabled(entry.enabled);
                item.setState(match entry.check_state {
                    MenuCheckState::On => NSControlStateValueOn,
                    MenuCheckState::Off => NSControlStateValueOff,
                });
                if let Some(help) = &entry.help {
                    item.setToolTip(Some(&NSString::from_str(help)));
                }
                menu.addItem(&item);
            }
        }
    }
}

/// Marks `menuNeedsUpdate:` as running for the scope it guards.
///
/// The identity of an `NSMenu` for the tracking session: its object address,
/// stable for the object's life and never reused while it is alive.
fn menu_identity(menu: &NSMenu) -> MenuIdentity {
    MenuIdentity::new(std::ptr::from_ref(menu) as usize)
}

/// `menuWillOpen:`: from here until the matching close the bar must not
/// change under the user (GH #983 N2).
fn handle_menu_will_open(delegate: &NeomacsMenuBarDelegate, menu: &NSMenu) {
    delegate
        .ivars()
        .shared
        .borrow_mut()
        .tracking
        .menu_will_open(menu_identity(menu));
}

/// `menuDidClose:`. The outermost close hands the recompute plan that waited
/// to the render loop's normal apply path and wakes it; no Lisp runs here.
fn handle_menu_did_close(delegate: &NeomacsMenuBarDelegate, menu: &NSMenu) {
    let ivars = delegate.ivars();
    let wake = {
        let mut shared = ivars.shared.borrow_mut();
        match shared.tracking.menu_did_close(menu_identity(menu)) {
            TrackingClose::OuterClosed(Some(plan)) => {
                shared.held_plans.push_back(plan);
                shared.wake.clone()
            }
            TrackingClose::OuterClosed(None) | TrackingClose::InnerClosed => None,
            TrackingClose::Unbalanced => {
                tracing::debug!("macOS native menu bar: menuDidClose: without a menuWillOpen:");
                None
            }
        }
    };
    if let Some(wake) = wake {
        let _ = wake.wake_up();
    }
}

/// Bring `[NSApp mainMenu]` to `plan`, or hold it while a menu is open.
fn apply_menu_bar_plan(
    mtm: MainThreadMarker,
    delegate: &NeomacsMenuBarDelegate,
    shared: &Rc<RefCell<MenuBarSharedState>>,
    plan: MenuBarSyncPlan,
) {
    {
        let mut shared = shared.borrow_mut();
        if plan.is_recompute() && shared.tracking.is_open() {
            // The plan waits in the session; it is applied, and reported,
            // by `apply_held_plans` once the outermost menu has closed.
            #[cfg(feature = "gui-test-control")]
            {
                shared.plan_held = true;
            }
            shared.tracking.hold(plan);
            return;
        }
    }
    let discarded = shared.borrow_mut().slots.note_plan_applied(&plan);
    sync_ns_main_menu(mtm, delegate, &plan);
    if let Some(generation) = discarded {
        // The same blocking send a selection uses: the evaluator must learn
        // this, in order, before anything else is asked about those items.
        if let Err(err) = delegate
            .ivars()
            .input_tx
            .send(InputEvent::NativeMenuBarItemsDiscarded { generation })
        {
            tracing::debug!(
                "macOS menu bar discard notice dropped because the input channel disconnected: {:?}",
                err.0
            );
        }
    }
}

/// Restores the flag's previous value rather than clearing it: the guard
/// states "the flag is as it was", so a re-entrant call that finds the flag
/// set returns early and can never leave it cleared behind the outer call.
struct MenuUpdateGuard<'a> {
    flag: &'a Cell<bool>,
    previous: bool,
}

impl<'a> MenuUpdateGuard<'a> {
    fn raise(flag: &'a Cell<bool>) -> Self {
        let previous = flag.replace(true);
        Self { flag, previous }
    }
}

impl Drop for MenuUpdateGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(self.previous);
    }
}

/// Maximum time `menuNeedsUpdate:` waits for the Main evaluator to service a
/// full-bar deep refresh (all top-level menus + hooks) before falling back to
/// the last valid cached snapshot.
const MENU_REFRESH_TIMEOUT: Duration = Duration::from_millis(150);

fn handle_menu_needs_update(delegate: &NeomacsMenuBarDelegate, menu: &NSMenu) {
    let ivars = delegate.ivars();
    if ivars.in_menu_needs_update.get() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let (should_refresh, generation, frame_id, fallback_cached) = {
        let state = ivars.shared.borrow();
        let title = menu.title().to_string();
        let fallback_cached = state.slots.fallback_cached_for_title(&title);
        (
            state.slots.needs_deep_fill(),
            state.slots.generation,
            state.slots.frame_id,
            fallback_cached,
        )
    };
    if !should_refresh {
        return;
    }

    let _guard = MenuUpdateGuard::raise(&ivars.in_menu_needs_update);
    let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
    // GNU `menuNeedsUpdate:` (`src/nsmenu.m:505-511`) calls
    // `ns_update_menubar(SELECTED_FRAME(), true)`, refilling every stale
    // submenu in the bar in one deep pass (`pane_key: None`).
    let sent = ivars
        .input_tx
        .try_send(InputEvent::NativeMenuBarRefreshRequest {
            generation,
            frame_id,
            pane_key: None,
            reply_tx,
        })
        .is_ok();

    if !sent {
        return;
    }
    // The evaluator keeps running Lisp while this wait holds the AppKit
    // thread, so it may need the clipboard worker (`Edit -> Paste`'s
    // `:enable` form). Nothing else is serviced: see `wait_for_deep_fill`.
    let mut service_clipboard = |command: ClipboardCommand| {
        let sender = ivars.shared.borrow().clipboard.clone();
        match sender {
            Some(clipboard) => clipboard.submit(command),
            None => {
                let error = neomacs_display_protocol::SelectionError::Transport {
                    operation: command.operation(),
                    detail: "clipboard service unavailable during menu refresh".to_owned(),
                };
                crate::clipboard::reject_command(command, &error)
            }
        }
    };
    let mut deferred = VecDeque::new();
    let reply = wait_for_deep_fill(
        &reply_rx,
        &ivars.cmd_rx,
        &mut service_clipboard,
        &mut deferred,
        MENU_REFRESH_TIMEOUT,
    );
    {
        let mut shared = ivars.shared.borrow_mut();
        shared.deferred_commands.extend(deferred);
        #[cfg(feature = "gui-test-control")]
        {
            shared.last_deep_reply = Some(match reply {
                DeepReply::Filled(_) => "filled",
                DeepReply::Aborted => "aborted",
                DeepReply::TimedOut => "timeout",
            });
        }
    }

    match reply {
        DeepReply::Filled(fresh_snapshot) => {
            let plan = ivars
                .shared
                .borrow_mut()
                .slots
                .apply_snapshot(&fresh_snapshot);
            if let Some(plan) = plan {
                apply_menu_bar_plan(mtm, delegate, &ivars.shared, plan);
            }
        }
        DeepReply::Aborted => {
            // The evaluator left a menu-bar hook by a throw and dropped the
            // reply without answering. The slots stay Stale, so the next
            // `menuNeedsUpdate:` asks again; GNU likewise leaves the menu as
            // the interrupted pass had it.
            tracing::info!(
                "macOS native menu bar deep refresh aborted: the evaluator threw out of a menu-bar hook"
            );
        }
        DeepReply::TimedOut => {
            tracing::warn!(
                timeout_ms = MENU_REFRESH_TIMEOUT.as_millis(),
                "macOS native menu bar deep refresh timed out"
            );
            // Evaluator busy in long Lisp beyond MENU_REFRESH_TIMEOUT:
            // keep the last cached pane items stamped with their ORIGINAL
            // build `(generation, frame_id, pane_key)` so stale items can
            // never masquerade as the current generation.
            if let Some(cached) = fallback_cached
                && menu.numberOfItems() == 0
            {
                populate_menu(
                    mtm,
                    menu,
                    delegate,
                    &cached.items,
                    cached.generation,
                    cached.frame_id,
                    &cached.pane_key,
                );
            }
        }
    }
}

// ============================================================================
// In-process test control driver (opt-in feature `gui-test-control` / `test`)
// ============================================================================

#[cfg(feature = "gui-test-control")]
fn spawn_test_control_watcher(proxy: EventLoopProxy) -> Option<MenuBarTestControlState> {
    let dir = PathBuf::from(std::env::var_os("NEOMACS_MACOS_MENU_TEST_CONTROL")?);
    let (tx, rx) = crossbeam_channel::unbounded();
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let stop_worker = Arc::clone(&stop);
    let cmd_path = dir.join("cmd");
    let reply_path = dir.join("reply");
    std::thread::Builder::new()
        .name("macos-menu-test-ctrl".to_owned())
        .spawn(move || {
            let (lock, cvar) = &*stop_worker;
            let mut stopped = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            while !*stopped {
                if let Ok(cmd) = std::fs::read_to_string(&cmd_path) {
                    let _ = std::fs::remove_file(&cmd_path);
                    let trimmed = cmd.trim().to_owned();
                    if !trimmed.is_empty() {
                        if tx
                            .send(TestControlCommand {
                                cmd: trimmed,
                                reply_path: reply_path.clone(),
                            })
                            .is_err()
                        {
                            break;
                        }
                        proxy.wake_up();
                    }
                }
                match cvar.wait_timeout(stopped, Duration::from_millis(5)) {
                    Ok((guard, _)) => stopped = guard,
                    Err(_) => break,
                }
            }
        })
        .ok()?;
    Some(MenuBarTestControlState { rx, stop })
}

#[cfg(feature = "gui-test-control")]
impl MacosMenuBarHost {
    fn execute_test_command(&mut self, mtm: MainThreadMarker, cmd: &str) -> String {
        let parts: Vec<&str> = cmd.split('\t').collect();
        match parts.first().copied() {
            Some("inspect") => self.inspect_json(mtm),
            Some("refresh") => {
                let pane_title = parts.get(1).copied().unwrap_or("");
                if let Some((_delegate, menu)) = self.find_top_level_submenu(mtm, pane_title) {
                    // Exercise AppKit's real Objective-C `-[NSMenuDelegate menuNeedsUpdate:]`
                    // selector dispatch through the live `menu.delegate()` installed on AppKit,
                    // honoring the live typed `MenuSlotFill` state (Stale | Filled) without
                    // artificially forcing staleness.
                    if let Some(delegate) = menu.delegate() {
                        delegate.menuNeedsUpdate(&menu);
                    }
                }
                self.inspect_json(mtm)
            }
            Some("trigger") => {
                let Some(pane_title) = parts.get(1).copied() else {
                    return r#"{"ok":false,"error":"missing pane"}"#.to_owned();
                };
                let path = &parts[2..];
                if path.is_empty() {
                    return r#"{"ok":false,"error":"missing item path"}"#.to_owned();
                }
                match self.trigger_real_menu_item(mtm, pane_title, path) {
                    Ok((generation, fid, pane_key, tag)) => serde_json::json!({
                        "ok": true,
                        "generation": generation.get(),
                        "frame_id": fid.0,
                        "pane_key": pane_key,
                        "tag": tag,
                    })
                    .to_string(),
                    Err(err) => serde_json::json!({ "ok": false, "error": err }).to_string(),
                }
            }
            Some("app-menu") => serde_json::json!({
                "ok": true,
                "items": application_menu_items(mtm),
            })
            .to_string(),
            Some("trigger-app") => {
                let title = parts.get(1).copied().unwrap_or("");
                match trigger_application_menu_item(mtm, title) {
                    Ok(()) => r#"{"ok":true}"#.to_owned(),
                    Err(err) => serde_json::json!({ "ok": false, "error": err }).to_string(),
                }
            }
            Some("trigger_stale") => {
                let generation = parts
                    .get(1)
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let fid = parts
                    .get(2)
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let pane_key = parts.get(3).copied().unwrap_or("").to_owned();
                let tag = parts
                    .get(4)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                let sent = self.input_tx.as_ref().is_some_and(|tx| {
                    tx.send(InputEvent::NativeMenuBarSelection {
                        generation: MenuBarGeneration::from_test_index(generation),
                        frame_id: FrameId(fid),
                        pane_key,
                        item_id: tag,
                    })
                    .is_ok()
                });
                format!(r#"{{"ok":{sent}}}"#)
            }
            Some("track") => {
                let pane_title = parts.get(1).copied().unwrap_or("");
                let item_label = parts.get(2).copied().unwrap_or("");
                let seconds = parts
                    .get(3)
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(2);
                let scheduled = self.delegate.clone().is_some_and(|delegate| {
                    let probe = NeomacsMenuTrackingProbe::new(
                        mtm,
                        delegate,
                        pane_title.to_owned(),
                        item_label.to_owned(),
                        seconds,
                    );
                    // SAFETY: `run` takes no argument. The callout runs on the
                    // main thread once this event handler has returned.
                    unsafe {
                        let _: () = msg_send![
                            &*probe,
                            performSelectorOnMainThread: sel!(run),
                            withObject: Option::<&AnyObject>::None,
                            waitUntilDone: false
                        ];
                    }
                    true
                });
                serde_json::json!({ "ok": scheduled, "scheduled": scheduled }).to_string()
            }
            _ => r#"{"ok":false,"error":"unknown command"}"#.to_owned(),
        }
    }

    fn find_top_level_submenu(
        &self,
        mtm: MainThreadMarker,
        pane_title: &str,
    ) -> Option<(Retained<NeomacsMenuBarDelegate>, Retained<NSMenu>)> {
        let submenu = top_level_submenu(mtm, pane_title)?;
        Some((self.delegate.clone()?, submenu))
    }

    fn trigger_real_menu_item(
        &self,
        mtm: MainThreadMarker,
        pane_title: &str,
        path: &[&str],
    ) -> Result<(MenuBarGeneration, FrameId, String, u32), String> {
        trigger_menu_item(mtm, pane_title, path)
    }

    fn inspect_json(&self, mtm: MainThreadMarker) -> String {
        let (generation, frame_id, enabled, slot_fills, last_deep_reply, menu_open) = {
            let s = self.shared.borrow();
            let fills: Vec<MenuSlotFill> = s.slots.slots.iter().map(|slot| slot.fill).collect();
            (
                s.slots.generation,
                s.slots.frame_id,
                s.slots.enabled,
                fills,
                s.last_deep_reply,
                s.tracking.is_open(),
            )
        };
        let current_panes_len = slot_fills.len();
        let app = NSApplication::sharedApplication(mtm);
        let mut panes = Vec::new();
        let (has_main_menu, main_menu_count) = if let Some(main_menu) = app.mainMenu() {
            let count = main_menu.numberOfItems();
            for idx in 1..count {
                let Some(item) = main_menu.itemAtIndex(idx) else {
                    continue;
                };
                let items = item
                    .submenu()
                    .map(|sub| inspect_menu_items(&sub))
                    .unwrap_or_default();
                panes.push(NativeMenuBarInspectPane {
                    title: item.title().to_string(),
                    items,
                });
            }
            (true, count)
        } else {
            (false, 0)
        };
        fn item_to_json(item: &NativeMenuBarInspectItem) -> serde_json::Value {
            serde_json::json!({
                "title": item.title,
                "enabled": item.enabled,
                "checked": item.checked,
                "separator": item.separator,
                "submenu": item.submenu.iter().map(item_to_json).collect::<Vec<_>>(),
            })
        }
        let panes_json: Vec<serde_json::Value> = panes
            .iter()
            .enumerate()
            .map(|(idx, pane)| {
                let (fill_name, filled_gen) = match slot_fills.get(idx).copied() {
                    Some(MenuSlotFill::Filled(filled_generation)) => {
                        ("filled", Some(filled_generation.get()))
                    }
                    Some(MenuSlotFill::Stale) | None => ("stale", None),
                };
                serde_json::json!({
                    "title": pane.title,
                    "fill": fill_name,
                    "filled_generation": filled_gen,
                    "items": pane.items.iter().map(item_to_json).collect::<Vec<_>>(),
                })
            })
            .collect();
        serde_json::json!({
            "ok": true,
            "generation": generation.get(),
            "frame_id": frame_id.0,
            "enabled": enabled,
            "current_panes_len": current_panes_len,
            "has_main_menu": has_main_menu,
            "main_menu_count": main_menu_count,
            "last_deep_reply": last_deep_reply,
            "menu_open": menu_open,
            "panes": panes_json,
        })
        .to_string()
    }
}

/// The application menu, which is the first item of `[NSApp mainMenu]`.
#[cfg(feature = "gui-test-control")]
fn application_menu(mtm: MainThreadMarker) -> Option<Retained<NSMenu>> {
    NSApplication::sharedApplication(mtm)
        .mainMenu()?
        .itemAtIndex(0)?
        .submenu()
}

/// The application menu's items in order, with their key equivalents.
#[cfg(feature = "gui-test-control")]
fn application_menu_items(mtm: MainThreadMarker) -> Vec<serde_json::Value> {
    let Some(menu) = application_menu(mtm) else {
        return Vec::new();
    };
    (0..menu.numberOfItems())
        .filter_map(|idx| menu.itemAtIndex(idx))
        .map(|item| {
            let separator = item.isSeparatorItem();
            serde_json::json!({
                "title": if separator { String::new() } else { item.title().to_string() },
                "separator": separator,
                "enabled": item.isEnabled(),
                "key_equivalent": item.keyEquivalent().to_string(),
                "command_only": item.keyEquivalentModifierMask()
                    == NSEventModifierFlags::Command,
                "command_option": item.keyEquivalentModifierMask()
                    == (NSEventModifierFlags::Command | NSEventModifierFlags::Option),
                "has_submenu": item.submenu().is_some(),
            })
        })
        .collect()
}

/// Run one application-menu item's target and action, as a click on it does.
#[cfg(feature = "gui-test-control")]
fn trigger_application_menu_item(mtm: MainThreadMarker, title: &str) -> Result<(), String> {
    let menu = application_menu(mtm).ok_or("no application menu")?;
    let index = (0..menu.numberOfItems())
        .find(|&idx| {
            menu.itemAtIndex(idx)
                .is_some_and(|item| !item.isSeparatorItem() && item.title().to_string() == title)
        })
        .ok_or_else(|| format!("application menu item not found: {title}"))?;
    menu.performActionForItemAtIndex(index);
    Ok(())
}

/// The submenu of the top-level slot titled `pane_title` on `[NSApp mainMenu]`.
#[cfg(feature = "gui-test-control")]
fn top_level_submenu(mtm: MainThreadMarker, pane_title: &str) -> Option<Retained<NSMenu>> {
    let main_menu = NSApplication::sharedApplication(mtm).mainMenu()?;
    for idx in 1..main_menu.numberOfItems() {
        let Some(item) = main_menu.itemAtIndex(idx) else {
            continue;
        };
        if item.title().to_string() == pane_title
            && let Some(submenu) = item.submenu()
        {
            return Some(submenu);
        }
    }
    None
}

#[cfg(feature = "gui-test-control")]
fn trigger_menu_item(
    mtm: MainThreadMarker,
    pane_title: &str,
    path: &[&str],
) -> Result<(MenuBarGeneration, FrameId, String, u32), String> {
    let mut current_menu = top_level_submenu(mtm, pane_title)
        .ok_or_else(|| format!("pane not found: {pane_title}"))?;
    if current_menu.numberOfItems() == 0
        && let Some(delegate) = current_menu.delegate()
    {
        delegate.menuNeedsUpdate(&current_menu);
    }

    for (depth, target_label) in path.iter().enumerate() {
        let is_leaf = depth + 1 == path.len();
        let mut matched_idx = None;
        for idx in 0..current_menu.numberOfItems() {
            let Some(item) = current_menu.itemAtIndex(idx) else {
                continue;
            };
            if item.isSeparatorItem() {
                continue;
            }
            let full_title = item.title().to_string();
            let base_title = full_title.split('\t').next().unwrap_or(&full_title);
            if base_title == *target_label || full_title == *target_label {
                matched_idx = Some((idx, item));
                break;
            }
        }
        let Some((idx, item)) = matched_idx else {
            return Err(format!("menu item not found: {target_label}"));
        };
        if is_leaf {
            let (generation, fid, pane_key, tag) = item
                .representedObject()
                .and_then(|obj| obj.downcast::<NeomacsMenuItemStamp>().ok())
                .map(|stamp| {
                    let iv = stamp.ivars();
                    (iv.generation, iv.frame_id, iv.pane_key.clone(), iv.item_id)
                })
                .unwrap_or_else(|| {
                    (
                        MenuBarGeneration::ZERO,
                        FrameId(0),
                        String::new(),
                        u32::try_from(item.tag()).unwrap_or(0),
                    )
                });
            // Drive the real AppKit target/action path without TCC/CGEvent.
            current_menu.performActionForItemAtIndex(idx);
            return Ok((generation, fid, pane_key, tag));
        }
        current_menu = item
            .submenu()
            .ok_or_else(|| format!("expected submenu at: {target_label}"))?;
    }
    Err("empty menu item path".to_owned())
}

/// N2 measurement (GH #983): start real AppKit tracking of one top-level
/// pane's menu, cancel it from the main queue after `seconds`, and report
/// the menu's items before and after. The caller crosses a recompute
/// boundary from Lisp while the tracking holds the AppKit thread; then
/// `item_label` is triggered the way a click on it would be, while the
/// menu still shows the items the user was looking at.

/// The N2 measurement (GH #983): open one top-level pane's menu under real
/// AppKit tracking, end it after `seconds`, and report the menu's items
/// before and after. The caller crosses a recompute boundary from Lisp while
/// the tracking holds the AppKit thread; then `item_label` is triggered the
/// way a click on it would be, while the menu still shows the items the user
/// was looking at. Runs inside the probe's own run loop callout, never in a
/// winit event handler: `probe` is the stop timer's target.
#[cfg(feature = "gui-test-control")]
fn tracking_probe(
    mtm: MainThreadMarker,
    probe: &NeomacsMenuTrackingProbe,
    pane_title: &str,
    item_label: &str,
    seconds: u64,
) -> Result<serde_json::Value, String> {
    let menu = top_level_submenu(mtm, pane_title)
        .ok_or_else(|| format!("pane not found: {pane_title}"))?;
    if menu.numberOfItems() == 0
        && let Some(delegate) = menu.delegate()
    {
        delegate.menuNeedsUpdate(&menu);
    }
    let titles = |menu: &NSMenu| -> Vec<String> {
        (0..menu.numberOfItems())
            .filter_map(|idx| menu.itemAtIndex(idx))
            .map(|item| item.title().to_string())
            .collect()
    };
    let before = titles(&menu);
    // The observed hand-off: a tick in tracking mode waits for a recompute to
    // be held, performs the sibling deep fill, and ends the tracking. The
    // fixed stop timer below is only a hang backstop.
    let hold_timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            0.02,
            probe,
            sel!(holdTick:),
            None,
            true,
        )
    };
    unsafe {
        NSRunLoop::mainRunLoop().addTimer_forMode(
            &hold_timer,
            &NSString::from_str("NSEventTrackingRunLoopMode"),
        );
    }
    // A menu's tracking loop runs the main run loop in the event-tracking
    // mode. Main-queue blocks and default-mode timers do not run there, so
    // the cancel is a timer added to that very mode before tracking starts.
    // SAFETY: `probe` and `menu` are live main-thread objects, and the
    // selector's argument type matches `stop:`'s `NSTimer` parameter.
    let stop_timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            seconds as f64,
            probe,
            sel!(stop:),
            Some(&menu),
            false,
        )
    };
    // SAFETY: called on the main thread; the run loop retains the timer.
    unsafe {
        NSRunLoop::mainRunLoop().addTimer_forMode(
            &stop_timer,
            &NSString::from_str("NSEventTrackingRunLoopMode"),
        );
    }
    // Belt and braces: one second later a helper thread posts an Escape
    // key event. A menu's tracking loop takes its events from the
    // application queue whatever run loop mode it runs in, so this ends
    // the tracking also where the timer's mode is not the one in use.
    let escape = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        objc2_foundation::NSPoint::new(240.0, 200.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        &NSString::from_str("\x1b"),
        &NSString::from_str("\x1b"),
        false,
        53,
    );
    if let Some(escape) = escape {
        let app_address = Retained::as_ptr(&NSApplication::sharedApplication(mtm)) as usize;
        let escape_address = Retained::as_ptr(&escape) as usize;
        let worker = std::thread::Builder::new()
            .name("macos-menu-track-escape".to_owned())
            .spawn(move || {
                // SAFETY: both addresses are live objects, allocated on
                // the main thread and retained again before any use.
                unsafe {
                    let app = Retained::retain(app_address as *mut NSApplication);
                    let escape = Retained::retain(escape_address as *mut NSEvent);
                    std::thread::sleep(Duration::from_secs(seconds + 1));
                    if let (Some(app), Some(escape)) = (app.as_ref(), escape.as_ref()) {
                        app.postEvent_atStart(escape, false);
                        track_debug("escape key event posted");
                    }
                }
            });
        let _ = worker;
    }
    if let Some(dir) = std::env::var_os("NEOMACS_MACOS_MENU_TEST_CONTROL") {
        let _ = std::fs::write(PathBuf::from(dir).join("tracking"), "open");
    }
    track_debug("before popUp");
    // Blocks in AppKit's tracking loop until the stop timer fires.
    let shown = menu.popUpMenuPositioningItem_atLocation_inView(
        None,
        objc2_foundation::NSPoint::new(240.0, 200.0),
        None,
    );
    track_debug("after popUp");
    let after = titles(&menu);
    // The sibling deep fill retitles the dynamic item (GNU refills every slot
    // by index), so the user clicks the title they now see. Keep the exact
    // label first: every caller that did not cross a fill is unaffected.
    let click = match trigger_menu_item(mtm, pane_title, &[item_label]) {
        Err(first) => {
            let seen = top_level_submenu(mtm, pane_title).and_then(|menu| {
                (0..menu.numberOfItems())
                    .filter_map(|idx| menu.itemAtIndex(idx))
                    .map(|item| item.title().to_string())
                    .find(|title| {
                        item_label
                            .rsplit_once(" v")
                            .is_some_and(|(prefix, _)| title.starts_with(&format!("{prefix} v")))
                    })
            });
            match seen {
                Some(title) => trigger_menu_item(mtm, pane_title, &[title.as_str()]),
                None => Err(first),
            }
        }
        ok => ok,
    };
    let click = match click {
        Ok((generation, frame_id, pane_key, tag)) => serde_json::json!({
            "ok": true,
            "generation": generation.get(),
            "frame_id": frame_id.0,
            "pane_key": pane_key,
            "tag": tag,
        }),
        Err(error) => serde_json::json!({ "ok": false, "error": error }),
    };
    let plan_held = probe.ivars().delegate.ivars().shared.borrow().plan_held;
    Ok(serde_json::json!({
        "ok": true,
        "shown": shown,
        "plan_held": plan_held,
        "tracked_seconds": seconds,
        "before": before,
        "after": after,
        "unchanged_during_tracking": before == after,
        "click": click,
    }))
}

/// The probe callout's last step: the report goes to `track-report` beside
/// the control channel, by a rename so a reader never sees a partial file.
#[cfg(feature = "gui-test-control")]
fn run_tracking_probe(mtm: MainThreadMarker, probe: &NeomacsMenuTrackingProbe) {
    let ivars = probe.ivars();
    let report = match tracking_probe(
        mtm,
        probe,
        &ivars.pane_title,
        &ivars.item_label,
        ivars.seconds,
    ) {
        Ok(report) => report,
        Err(err) => serde_json::json!({ "ok": false, "error": err }),
    };
    if let Some(dir) = std::env::var_os("NEOMACS_MACOS_MENU_TEST_CONTROL") {
        let dir = PathBuf::from(dir);
        let staged = dir.join("track-report.tmp");
        if std::fs::write(&staged, report.to_string()).is_ok() {
            let _ = std::fs::rename(&staged, dir.join("track-report"));
        }
    }
}

#[cfg(feature = "gui-test-control")]
fn inspect_menu_items(menu: &NSMenu) -> Vec<NativeMenuBarInspectItem> {
    let mut out = Vec::new();
    for idx in 0..menu.numberOfItems() {
        let Some(item) = menu.itemAtIndex(idx) else {
            continue;
        };
        let separator = item.isSeparatorItem();
        let title = if separator {
            String::new()
        } else {
            item.title().to_string()
        };
        let submenu = item
            .submenu()
            .map(|sub| inspect_menu_items(&sub))
            .unwrap_or_default();
        out.push(NativeMenuBarInspectItem {
            title,
            enabled: item.isEnabled(),
            checked: item.state() == NSControlStateValueOn,
            separator,
            submenu,
        });
    }
    out
}
