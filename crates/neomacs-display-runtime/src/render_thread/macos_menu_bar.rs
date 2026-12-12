//! Native macOS global screen menu bar (`[NSApp setMainMenu:]`, GNU `nsmenu.m`).
//!
//! Runs strictly on the AppKit/winit OS main thread. Preserves the macOS
//! Application menu at index 0 (whose Quit item is owned by
//! `macos_quit_redirect.rs`), populates Emacs top-level panes at indices `1..N`,
//! lazily refreshes submenu trees via `-[NSMenuDelegate menuNeedsUpdate:]`
//! against the Main evaluator thread (bounded timeout, zero Lisp off Main), and
//! routes `[NSMenuItem]` actions back through `InputEvent::NativeMenuBarSelection`.

use crate::thread_comm::InputEvent;
use crossbeam_channel::Sender;
use neomacs_display_protocol::menu::{
    MenuCheckState, NativeMenuBarItem, NativeMenuBarItemKind, NativeMenuBarPane,
    NativeMenuBarSnapshot,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuDelegate,
    NSMenuItem,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, ns_string};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use winit::event_loop::EventLoopProxy;

#[cfg(feature = "gui-test-control")]
use crossbeam_channel::Receiver;
#[cfg(feature = "gui-test-control")]
use neomacs_display_protocol::menu::{NativeMenuBarInspectItem, NativeMenuBarInspectPane};
#[cfg(feature = "gui-test-control")]
use std::path::PathBuf;
#[cfg(feature = "gui-test-control")]
use std::sync::{Arc, Condvar, Mutex};

/// Maximum time `menuNeedsUpdate:` waits for the Main evaluator to service a
/// lazy refresh before falling back to the last valid cached snapshot.
const MENU_REFRESH_TIMEOUT: Duration = Duration::from_millis(150);

struct MenuItemStampIvars {
    generation: u64,
    frame_id: u64,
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
        generation: u64,
        frame_id: u64,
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
            if ivars.generation == 0 || ivars.item_id == 0 {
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
        shared: Rc<RefCell<MenuBarSharedState>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuBarDelegateIvars {
            input_tx,
            shared,
            in_menu_needs_update: Cell::new(false),
        });
        // SAFETY: designated `NSObject` initializer after ivar setup.
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Clone)]
struct CachedPaneItems {
    generation: u64,
    frame_id: u64,
    pane_key: String,
    items: Vec<NativeMenuBarItem>,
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
    generation: u64,
    frame_id: u64,
    enabled: bool,
    needs_update: bool,
    /// Last applied snapshot panes (shallow or deep), used to detect top-level
    /// heading identity changes at each slot and resolve pane keys.
    current_panes: Vec<NativeMenuBarPane>,
    /// Last per-pane resolved items cached with their original build
    /// `(generation, frame_id, pane_key)` for fallback when the evaluator is
    /// busy in long Lisp past `MENU_REFRESH_TIMEOUT` (deliberate divergence
    /// from single-threaded GNU, tracked in `LOCAL-ISSUES.md`).
    cached_pane_items: HashMap<String, CachedPaneItems>,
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
    pub(super) fn install(&mut self, input_tx: &Sender<InputEvent>, proxy: EventLoopProxy) {
        if self.installed {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("macOS native menu bar setup skipped: not on AppKit main thread");
            return;
        };
        let delegate = NeomacsMenuBarDelegate::new(mtm, input_tx.clone(), Rc::clone(&self.shared));
        #[cfg(feature = "gui-test-control")]
        let test_control = spawn_test_control_watcher(proxy);
        #[cfg(not(feature = "gui-test-control"))]
        let _ = proxy;
        self.delegate = Some(delegate);
        self.input_tx = Some(input_tx.clone());
        #[cfg(feature = "gui-test-control")]
        {
            self.test_control = test_control;
        }
        let pending = {
            let state = self.shared.borrow();
            if state.generation > 0 {
                Some(NativeMenuBarSnapshot {
                    generation: state.generation,
                    frame_id: state.frame_id,
                    enabled: state.enabled,
                    panes: state.current_panes.clone(),
                })
            } else {
                None
            }
        };
        self.installed = true;
        if let Some(snapshot) = pending {
            self.apply_snapshot(snapshot);
        }
    }

    /// Apply a shallow or deep [`NativeMenuBarSnapshot`] to `[NSApp mainMenu]`.
    pub(super) fn apply_snapshot(&mut self, snapshot: NativeMenuBarSnapshot) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let prev_pane_keys = {
            let mut state = self.shared.borrow_mut();
            let prev_keys: Vec<String> =
                state.current_panes.iter().map(|p| p.key.clone()).collect();
            let is_deep = snapshot.panes.iter().any(|p| p.items.is_some());
            if state.frame_id != snapshot.frame_id || !snapshot.enabled {
                state.cached_pane_items.clear();
            }
            state.generation = snapshot.generation;
            state.frame_id = snapshot.frame_id;
            state.enabled = snapshot.enabled;
            state.current_panes = snapshot.panes.clone();
            if is_deep {
                state.needs_update = false;
                for pane in &snapshot.panes {
                    if let Some(items) = &pane.items {
                        state.cached_pane_items.insert(
                            pane.key.clone(),
                            CachedPaneItems {
                                generation: snapshot.generation,
                                frame_id: snapshot.frame_id,
                                pane_key: pane.key.clone(),
                                items: items.clone(),
                            },
                        );
                    }
                }
            } else {
                state.needs_update = snapshot.enabled && !snapshot.panes.is_empty();
            }
            prev_keys
        };
        let Some(delegate) = self.delegate.clone() else {
            return;
        };
        sync_ns_main_menu(mtm, &delegate, &snapshot, &prev_pane_keys);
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
    snapshot: &NativeMenuBarSnapshot,
    prev_pane_keys: &[String],
) {
    let app = NSApplication::sharedApplication(mtm);
    let Some(main_menu) = app.mainMenu() else {
        return;
    };

    // Preserve index 0 (macOS Application menu with Quit redirect).
    let base_index: isize = if main_menu.numberOfItems() > 0 { 1 } else { 0 };

    if !snapshot.enabled || snapshot.panes.is_empty() {
        while main_menu.numberOfItems() > base_index {
            main_menu.removeItemAtIndex(main_menu.numberOfItems() - 1);
        }
        return;
    }

    let target_count = base_index + snapshot.panes.len() as isize;
    while main_menu.numberOfItems() > target_count {
        main_menu.removeItemAtIndex(main_menu.numberOfItems() - 1);
    }

    for (idx, pane) in snapshot.panes.iter().enumerate() {
        let slot_index = base_index + idx as isize;
        let title_ns = NSString::from_str(&pane.title);
        let slot_identity_changed = prev_pane_keys
            .get(idx)
            .is_some_and(|prev_key| prev_key != &pane.key);

        let top_item = if slot_index < main_menu.numberOfItems() {
            let item = main_menu.itemAtIndex(slot_index);
            if let Some(item) = item {
                item.setTitle(&title_ns);
                item
            } else {
                create_top_level_item(mtm, &title_ns, delegate, &main_menu)
            }
        } else {
            create_top_level_item(mtm, &title_ns, delegate, &main_menu)
        };

        let submenu = match top_item.submenu() {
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
        };

        if let Some(items) = &pane.items {
            submenu.removeAllItems();
            populate_menu(
                mtm,
                &submenu,
                delegate,
                items,
                snapshot.generation,
                snapshot.frame_id,
                &pane.key,
            );
        } else if slot_identity_changed {
            // Heading at this slot changed identity (e.g. a pane was inserted
            // before it): clear the previous pane's items so a busy-timeout
            // fallback cannot display another pane's contents under this title.
            submenu.removeAllItems();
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
    generation: u64,
    frame_id: u64,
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
                let child_menu = NSMenu::initWithTitle(mtm.alloc(), &title);
                child_menu.setAutoenablesItems(false);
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

struct MenuUpdateGuard<'a>(&'a Cell<bool>);

impl Drop for MenuUpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn handle_menu_needs_update(delegate: &NeomacsMenuBarDelegate, menu: &NSMenu) {
    let ivars = delegate.ivars();
    if ivars.in_menu_needs_update.get() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let (should_refresh, generation, frame_id, pane_key, fallback_cached) = {
        let state = ivars.shared.borrow();
        let title = menu.title().to_string();
        let pane_key = state
            .current_panes
            .iter()
            .find(|p| p.title == title)
            .map(|p| p.key.clone());
        let fallback_cached = pane_key
            .as_deref()
            .and_then(|key| state.cached_pane_items.get(key))
            .cloned();
        (
            state.enabled && !state.current_panes.is_empty(),
            state.generation,
            state.frame_id,
            pane_key,
            fallback_cached,
        )
    };
    if !should_refresh {
        return;
    }

    ivars.in_menu_needs_update.set(true);
    let _guard = MenuUpdateGuard(&ivars.in_menu_needs_update);
    let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
    let sent = ivars
        .input_tx
        .try_send(InputEvent::NativeMenuBarRefreshRequest {
            generation,
            frame_id,
            pane_key,
            reply_tx,
        })
        .is_ok();

    if sent {
        match reply_rx.recv_timeout(MENU_REFRESH_TIMEOUT) {
            Ok(fresh_snapshot) => {
                let prev_pane_keys = {
                    let mut state = ivars.shared.borrow_mut();
                    let prev_keys: Vec<String> =
                        state.current_panes.iter().map(|p| p.key.clone()).collect();
                    state.generation = fresh_snapshot.generation;
                    state.frame_id = fresh_snapshot.frame_id;
                    state.enabled = fresh_snapshot.enabled;
                    state.needs_update = false;
                    state.current_panes = fresh_snapshot.panes.clone();
                    for pane in &fresh_snapshot.panes {
                        if let Some(items) = &pane.items {
                            state.cached_pane_items.insert(
                                pane.key.clone(),
                                CachedPaneItems {
                                    generation: fresh_snapshot.generation,
                                    frame_id: fresh_snapshot.frame_id,
                                    pane_key: pane.key.clone(),
                                    items: items.clone(),
                                },
                            );
                        }
                    }
                    prev_keys
                };
                sync_ns_main_menu(mtm, delegate, &fresh_snapshot, &prev_pane_keys);
            }
            Err(_) => {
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
                    // selector dispatch through the live `menu.delegate()` installed on AppKit.
                    self.shared.borrow_mut().needs_update = true;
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
                        "generation": generation,
                        "frame_id": fid,
                        "pane_key": pane_key,
                        "tag": tag,
                    })
                    .to_string(),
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
                        generation,
                        frame_id: fid,
                        pane_key,
                        item_id: tag,
                    })
                    .is_ok()
                });
                format!(r#"{{"ok":{sent}}}"#)
            }
            _ => r#"{"ok":false,"error":"unknown command"}"#.to_owned(),
        }
    }

    fn find_top_level_submenu(
        &self,
        mtm: MainThreadMarker,
        pane_title: &str,
    ) -> Option<(Retained<NeomacsMenuBarDelegate>, Retained<NSMenu>)> {
        let delegate = self.delegate.clone()?;
        let app = NSApplication::sharedApplication(mtm);
        let main_menu = app.mainMenu()?;
        for idx in 1..main_menu.numberOfItems() {
            let Some(item) = main_menu.itemAtIndex(idx) else {
                continue;
            };
            if item.title().to_string() == pane_title
                && let Some(submenu) = item.submenu()
            {
                return Some((delegate, submenu));
            }
        }
        None
    }

    fn trigger_real_menu_item(
        &self,
        mtm: MainThreadMarker,
        pane_title: &str,
        path: &[&str],
    ) -> Result<(u64, u64, String, u32), String> {
        let (_delegate, mut current_menu) = self
            .find_top_level_submenu(mtm, pane_title)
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
                        (0, 0, String::new(), u32::try_from(item.tag()).unwrap_or(0))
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

    fn inspect_json(&self, mtm: MainThreadMarker) -> String {
        let (generation, frame_id, enabled, current_panes_len) = {
            let s = self.shared.borrow();
            (s.generation, s.frame_id, s.enabled, s.current_panes.len())
        };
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
            .map(|pane| {
                serde_json::json!({
                    "title": pane.title,
                    "items": pane.items.iter().map(item_to_json).collect::<Vec<_>>(),
                })
            })
            .collect();
        serde_json::json!({
            "ok": true,
            "generation": generation,
            "frame_id": frame_id,
            "enabled": enabled,
            "current_panes_len": current_panes_len,
            "has_main_menu": has_main_menu,
            "main_menu_count": main_menu_count,
            "panes": panes_json,
        })
        .to_string()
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
