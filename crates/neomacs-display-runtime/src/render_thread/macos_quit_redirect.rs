//! AppKit document opens and GNU's two native quit paths (nsterm.m:6588-6641).
//!
//! App-menu Quit posts the non-key `ns-power-off` event. System termination
//! asks `applicationShouldTerminate:`, whose optional native confirmation
//! reads only a scalar mirrored from completed Lisp variable writes.

use super::application_quit::{
    ALERT_FIRST_BUTTON_RETURN, AppMenuInsertion, KeyboardView, MenuDelivery, MenuRoute,
    MenuTrigger, PendingApplicationQuit, PendingShowPreferences, TERMINATE_CANCEL_RAW,
    TERMINATE_NOW_RAW, alert_accepted, native_reply, preferences_insertions,
    reply as termination_reply, route as menu_action_route, select_keyboard_view,
};
use crate::thread_comm::InputEvent;
use crossbeam_channel::{Sender, TrySendError};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Imp, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationDelegate,
    NSApplicationTerminateReply, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSView,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL, ns_string};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use winit::event_loop::EventLoopProxy;

// The pure policy's constants are also checked against the actual SDK ABI.
const _: () = assert!(ALERT_FIRST_BUTTON_RETURN == NSAlertFirstButtonReturn);
const _: () = assert!(TERMINATE_CANCEL_RAW == NSApplicationTerminateReply::TerminateCancel.0);
const _: () = assert!(TERMINATE_NOW_RAW == NSApplicationTerminateReply::TerminateNow.0);

struct QuitRedirectIvars {
    input_tx: Sender<InputEvent>,
    wake: EventLoopProxy,
    pending_files: RefCell<VecDeque<InputEvent>>,
}

static PENDING_QUIT: PendingApplicationQuit = PendingApplicationQuit::new();
static PENDING_PREFERENCES: PendingShowPreferences = PendingShowPreferences::new();
// Native callbacks cannot borrow an evaluator or a Lisp Value. Publication
// occurs after a successful canonical write, including let/unlet restoration.
// Buffer-local/per-thread context switches without a write still need an
// explicit native mirror resync, as with the other scalar DisplayHost mirrors.
static CONFIRM_QUIT: AtomicBool = AtomicBool::new(false);
static TERMINATE_INPUT: OnceLock<Sender<InputEvent>> = OnceLock::new();
static SELECTED_GUI_ROOT: AtomicU64 = AtomicU64::new(0);

/// The evaluator publishes only a native-root ID, never a Lisp/native object.
pub(super) fn set_selected_gui_frame(frame: Option<u64>) {
    SELECTED_GUI_ROOT.store(frame.unwrap_or(0), Ordering::Release);
}

/// Refresh only at native window creation, adoption and destruction edges.
/// Weak references do not keep a closed window's keyboard view alive.
pub(super) fn refresh_frame_views(frames: &super::frame_windows::GuiFrameWindowManager) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Some(_main_thread) = objc2::MainThreadMarker::new() else {
        return;
    };
    let mut views = BTreeMap::new();
    frames.for_each_top_level_window(|state| {
        let Some(window) = state.window() else { return };
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return;
        };
        // SAFETY: the borrowed winit handle guarantees a live NSView for this
        // borrow, and the marker above verifies AppKit's main thread. Only
        // an Objective-C weak reference escapes, never this raw pointer.
        let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
        views.insert(state.render.emacs_frame_id, Weak::new(view));
    });
    QUIT_REDIRECT.with(|slot| slot.borrow_mut().frame_views = views);
}

fn selected_frame_view() -> Option<Retained<NSView>> {
    let frame = SELECTED_GUI_ROOT.load(Ordering::Acquire);
    if frame == 0 {
        return None;
    }
    QUIT_REDIRECT.with(|slot| slot.borrow().frame_views.get(&frame).and_then(Weak::load))
}

pub(super) fn set_confirm_quit(enabled: bool) {
    CONFIRM_QUIT.store(enabled, Ordering::Release);
}

fn queue_quit(input_tx: &Sender<InputEvent>) {
    match PENDING_QUIT.native_terminate(input_tx) {
        MenuDelivery::Delivered => {}
        MenuDelivery::Deferred => tracing::warn!("application Quit deferred: input queue is full"),
        MenuDelivery::Disconnected => {
            tracing::warn!("application Quit dropped: input queue is disconnected")
        }
    }
}

/// The frame is the one selected now, as in GNU's `showPreferencesWindow:`
/// (`src/nsterm.m:6377`); zero leaves the evaluator to use its selected frame.
fn queue_show_preferences(input_tx: &Sender<InputEvent>) {
    let frame = SELECTED_GUI_ROOT.load(Ordering::Acquire);
    match PENDING_PREFERENCES.show(input_tx, frame) {
        MenuDelivery::Delivered => {}
        MenuDelivery::Deferred => {
            tracing::warn!("application Preferences deferred: input queue is full")
        }
        MenuDelivery::Disconnected => {
            tracing::warn!("application Preferences dropped: input queue is disconnected")
        }
    }
}

pub(super) fn preferences_is_pending() -> bool {
    PENDING_PREFERENCES.is_pending()
}

/// Retry without blocking AppKit, as `deliver_pending_quit` does.
pub(super) fn deliver_pending_preferences(input_tx: &Sender<InputEvent>) {
    match PENDING_PREFERENCES.retry(input_tx) {
        Some(MenuDelivery::Delivered) => {
            tracing::info!("application Preferences delivered after input drained")
        }
        Some(MenuDelivery::Disconnected) => {
            tracing::warn!("application Preferences dropped: input queue is disconnected")
        }
        Some(MenuDelivery::Deferred) | None => {}
    }
}

pub(super) fn quit_is_pending() -> bool {
    PENDING_QUIT.is_pending()
}

/// Retry without blocking AppKit, preserving the queue-full deferral contract.
pub(super) fn deliver_pending_quit(input_tx: &Sender<InputEvent>) {
    match PENDING_QUIT.retry(input_tx) {
        Some(MenuDelivery::Delivered) => {
            tracing::info!("application Quit delivered after input drained")
        }
        Some(MenuDelivery::Disconnected) => {
            tracing::warn!("application Quit dropped: input queue is disconnected")
        }
        Some(MenuDelivery::Deferred) | None => {}
    }
}

type Terminate = extern "C-unwind" fn(&NSApplication, Sel, Option<&AnyObject>);

/// Convert `Terminate` into Objective-C's erased `Imp` function pointer for
/// `NSApplication.terminate:` method swizzling.
///
/// Rust forbids `as` casts between function pointers of different signatures
/// (`error[E0605]`), and laundering through `usize` is prohibited; this helper
/// holds the single audited `transmute` site.
///
/// # Safety
///
/// `f` must match `NSApplication`'s exact `void(id, SEL, id)` ABI with
/// nullable sender, retain no borrowed Objective-C objects, and have
/// process-long code lifetime.
unsafe fn imp_from_terminate(f: Terminate) -> Imp {
    // SAFETY: Caller guarantees `f` matches Objective-C's `IMP` ABI for
    // `NSApplication.terminate:` (`void(id, SEL, id)`).
    unsafe { std::mem::transmute::<Terminate, Imp>(f) }
}

extern "C-unwind" fn terminate(
    _application: &NSApplication,
    _selector: Sel,
    _sender: Option<&AnyObject>,
) {
    // Like GNU's EmacsApp::terminate:, never call the superclass: only Lisp
    // may exit after save prompts and hooks. The sender is installed before
    // replacing the method and lives for this one global application's life.
    if let Some(input_tx) = TERMINATE_INPUT.get() {
        queue_quit(input_tx);
    }
}

fn install_terminate_override(app: &NSApplication, input_tx: &Sender<InputEvent>) {
    TERMINATE_INPUT.get_or_init(|| input_tx.clone());
    let Some(method) = app.class().instance_method(sel!(terminate:)) else {
        tracing::warn!("application Quit setup skipped: terminate: method is unavailable");
        return;
    };
    // Winit uses this same seam for sendEvent: (winit-appkit/src/app.rs).
    // Install after EventLoop creation, which initializes the global app.
    // SAFETY: `terminate` has NSApplication's exact void(id, SEL, id) ABI and
    // nullable sender. It imposes no extra requirements on callers, retains
    // no borrowed Objective-C objects, and has process-long code lifetime.
    let replacement = unsafe { imp_from_terminate(terminate) };
    if std::ptr::fn_addr_eq(replacement, method.implementation()) {
        return;
    }
    // SAFETY: as above; installation is on AppKit's main thread, and winit
    // supports only this single shared application/event loop. Like GNU's
    // override, this intentionally replaces termination for the app's life.
    let _original = unsafe { method.set_implementation(replacement) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QuitRedirectIvars]
    #[name = "NeomacsQuitRedirect"]
    struct QuitRedirect;

    // SAFETY: NSObject supplies this protocol's required object operations;
    // define_class! manages the Rust ivars and NSObject initialization.
    unsafe impl NSObjectProtocol for QuitRedirect {}

    // SAFETY: the optional selectors below have the NSApplicationDelegate
    // signatures, run on AppKit's main thread, and retain no borrowed values.
    unsafe impl NSApplicationDelegate for QuitRedirect {
        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            let paths = file_url_paths(urls);
            if !paths.is_empty() {
                self.ivars()
                    .pending_files
                    .borrow_mut()
                    .extend(paths.into_iter().map(|path| InputEvent::ApplicationOpenFile { path }));
                self.ivars().wake.wake_up();
            }
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn application_supports_secure_restorable_state(&self, _app: &NSApplication) -> bool {
            // GNU EmacsApp answers YES (nsterm.m:6583-6586).
            true
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            let reply = termination_reply(CONFIRM_QUIT.load(Ordering::Acquire), || {
                // No TLS RefCell borrow spans AppKit's nested modal loop.
                let alert = NSAlert::new(self.mtm());
                alert.setAlertStyle(NSAlertStyle::Critical);
                alert.setMessageText(&NSString::from_str(
                    "Exit requested.  Would you like to Save Buffers and Exit, or Cancel the request?",
                ));
                let _ = alert.addButtonWithTitle(&NSString::from_str("Save Buffers and Exit"));
                let _ = alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                alert_accepted(alert.runModal())
            });
            NSApplicationTerminateReply(native_reply(reply))
        }
    }

    impl QuitRedirect {
        #[unsafe(method(neomacsQuit:))]
        fn quit(&self, _sender: Option<&NSMenuItem>) {
            self.menu_action(|input_tx| queue_quit(input_tx));
        }

        #[unsafe(method(neomacsShowPreferences:))]
        fn show_preferences(&self, _sender: Option<&NSMenuItem>) {
            self.menu_action(|input_tx| queue_show_preferences(input_tx));
        }
    }
);

impl QuitRedirect {
    /// Run an application-menu item GNU also has: its key equivalent goes to
    /// the keyboard, and any other trigger takes the item's native action.
    fn menu_action(&self, native_action: impl FnOnce(&Sender<InputEvent>)) {
        let app = NSApplication::sharedApplication(self.mtm());
        let event = app.currentEvent();
        let trigger = match event.as_ref() {
            Some(event) if event.r#type() == NSEventType::KeyDown => {
                if event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Command)
                {
                    MenuTrigger::CommandKeyDown
                } else {
                    MenuTrigger::OtherKeyDown
                }
            }
            _ => MenuTrigger::NonKey,
        };
        match menu_action_route(trigger) {
            MenuRoute::Native => native_action(&self.ivars().input_tx),
            MenuRoute::Keyboard => {
                // GNU EmacsMenu::performKeyEquivalent: calls the selected
                // frame's keyDown: (nsmenu.m:519-525). Winit's initial
                // first responder is its keyboard view, inside a plain
                // content-view container (window_delegate.rs:893-904).
                // Let that view emit the real modifiers and key event;
                // Lisp's ns-command-modifier policy then applies normally.
                let key = app
                    .keyWindow()
                    .and_then(|window| window.initialFirstResponder());
                let main = app
                    .mainWindow()
                    .and_then(|window| window.initialFirstResponder());
                let selected = selected_frame_view();
                let view =
                    match select_keyboard_view(key.is_some(), main.is_some(), selected.is_some()) {
                        Some(KeyboardView::KeyWindow) => key,
                        Some(KeyboardView::MainWindow) => main,
                        Some(KeyboardView::SelectedFrame) => selected,
                        None => None,
                    };
                if let (Some(view), Some(event)) = (view, event) {
                    view.keyDown(&event);
                }
                // As in GNU, no selected view means the key equivalent
                // is consumed; it must not become the native action.
            }
        }
    }

    fn new(
        mtm: objc2::MainThreadMarker,
        input_tx: Sender<InputEvent>,
        wake: EventLoopProxy,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QuitRedirectIvars {
            input_tx,
            wake,
            pending_files: RefCell::default(),
        });
        // SAFETY: NSObject's designated initializer after subclass ivars.
        unsafe { msg_send![super(this), init] }
    }
}

struct QuitRedirectSlot {
    target: Option<Retained<QuitRedirect>>,
    // Window registration may precede target installation. Keep these weak
    // views in the same main-thread owner independently of target readiness.
    frame_views: BTreeMap<u64, Weak<NSView>>,
}

thread_local! {
    // AppKit's delegate/menu target references are weak. This existing
    // main-thread owner retains the target and tracks weak keyboard views,
    // without carrying any Lisp state across threads. Take retained objects
    // out and drop the borrow before AppKit/winit calls: they can re-enter
    // refresh_frame_views(), which needs to borrow this same owner mutably.
    static QUIT_REDIRECT: RefCell<QuitRedirectSlot> = const { RefCell::new(QuitRedirectSlot {
        target: None,
        frame_views: BTreeMap::new(),
    }) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// Launch Services can deliver document URLs before winit requests surfaces.
pub(super) fn install_delegate(input_tx: &Sender<InputEvent>, wake: EventLoopProxy) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        tracing::warn!("application delegate setup skipped: not on the AppKit main thread");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let target = QuitRedirect::new(mtm, input_tx.clone(), wake);
    QUIT_REDIRECT.with(|slot| slot.borrow_mut().target = Some(target.clone()));
    // Winit does not install an application delegate. AppKit holds this
    // reference weakly, so the main-thread slot owns it for the event loop.
    app.setDelegate(Some(ProtocolObject::from_ref(&*target)));
}

fn file_url_paths(urls: &NSArray<NSURL>) -> Vec<String> {
    urls.iter()
        .filter(|url| url.isFileURL())
        .filter_map(|url| url.filePathURL().and_then(|url| url.path()))
        .map(|path| path.to_string())
        .filter(|path| path.starts_with('/'))
        .collect()
}

/// Called by the running render app, after the evaluator has loaded the GUI
/// Lisp layer and the input bridge and initial window are available.
/// Returns true if the bounded input channel needs a later retry.
pub(super) fn deliver_pending_files() -> bool {
    let Some(target) = QUIT_REDIRECT.with(|slot| slot.borrow().target.clone()) else {
        return false;
    };
    let ivars = target.ivars();
    flush_pending_files(&mut ivars.pending_files.borrow_mut(), &ivars.input_tx)
}

fn flush_pending_files(pending: &mut VecDeque<InputEvent>, input_tx: &Sender<InputEvent>) -> bool {
    while let Some(event) = pending.pop_front() {
        match input_tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(event)) => {
                pending.push_front(event);
                return true;
            }
            Err(TrySendError::Disconnected(_)) => {
                pending.clear();
                tracing::warn!("application file opens dropped: input queue is disconnected");
                return false;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_open_file_decodes_file_urls_in_order() {
        let urls = NSArray::from_retained_slice(&[
            NSURL::URLWithString(&NSString::from_str("file:///tmp/a%20b%23%25.txt")).unwrap(),
            NSURL::URLWithString(&NSString::from_str("https://example.org/document.txt")).unwrap(),
            NSURL::URLWithString(&NSString::from_str("file:///tmp/%E6%96%87.txt")).unwrap(),
        ]);
        assert_eq!(file_url_paths(&urls), ["/tmp/a b#%.txt", "/tmp/文.txt"]);
    }

    #[test]
    fn application_open_file_retries_in_order_when_input_is_full() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let mut pending: VecDeque<_> = ["/tmp/cold one.txt", "/tmp/cold two.txt"]
            .into_iter()
            .map(|path| InputEvent::ApplicationOpenFile { path: path.into() })
            .collect();
        tx.try_send(InputEvent::ApplicationQuit { emacs_frame_id: 0 })
            .unwrap();
        assert!(flush_pending_files(&mut pending, &tx));
        assert!(matches!(
            rx.try_recv(),
            Ok(InputEvent::ApplicationQuit { .. })
        ));

        assert!(flush_pending_files(&mut pending, &tx));
        pending.push_back(InputEvent::ApplicationOpenFile {
            path: "/tmp/warm.txt".into(),
        });
        for (expected, more) in [
            ("/tmp/cold one.txt", true),
            ("/tmp/cold two.txt", false),
            ("/tmp/warm.txt", false),
        ] {
            assert!(
                matches!(rx.try_recv(), Ok(InputEvent::ApplicationOpenFile { path }) if path == expected)
            );
            assert_eq!(flush_pending_files(&mut pending, &tx), more);
        }
        assert!(rx.is_empty());
    }
}

/// Add GNU's Preferences item (nsterm.m:6075-6078) to winit's application
/// menu, and say whether it was added. Idempotent: the Quit installation
/// below can run more than once.
fn install_preferences_item(app_menu: &NSMenu, target: &Retained<QuitRedirect>) -> bool {
    let mut about_index = None;
    for index in 0..app_menu.numberOfItems() {
        let Some(action) = app_menu.itemAtIndex(index).and_then(|item| item.action()) else {
            continue;
        };
        if action == sel!(neomacsShowPreferences:) {
            return false;
        }
        if action == sel!(orderFrontStandardAboutPanel:) && about_index.is_none() {
            about_index = Some(index);
        }
    }
    let separator_follows_about = about_index
        .and_then(|about| app_menu.itemAtIndex(about + 1))
        .is_some_and(|item| item.isSeparatorItem());
    let (first, insertions) = preferences_insertions(
        about_index.and_then(|about| usize::try_from(about).ok()),
        separator_follows_about,
    );
    let mtm = target.mtm();
    for (offset, insertion) in insertions.iter().enumerate() {
        let item = match insertion {
            AppMenuInsertion::Separator => NSMenuItem::separatorItem(mtm),
            AppMenuInsertion::Preferences => {
                // SAFETY: the selector is defined on QuitRedirect above with
                // this one-argument signature; main-thread TLS retains the
                // target, which the item references weakly.
                unsafe {
                    let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        ns_string!("Preferences..."),
                        Some(sel!(neomacsShowPreferences:)),
                        ns_string!(","),
                    );
                    let target_object: Retained<AnyObject> = target.clone().into();
                    item.setTarget(Some(&target_object));
                    item
                }
            }
        };
        let Ok(index) = isize::try_from(first + offset) else {
            return false;
        };
        app_menu.insertItem_atIndex(&item, index);
    }
    true
}

/// Install the existing Quit menu and termination routing when winit resumes.
pub(super) fn install_quit_menu(input_tx: &Sender<InputEvent>) {
    if INSTALLED.with(Cell::get) {
        return;
    }
    let Some(target) = QUIT_REDIRECT.with(|slot| slot.borrow().target.clone()) else {
        return;
    };
    let app = NSApplication::sharedApplication(target.mtm());
    install_terminate_override(&app, input_tx);

    let Some(main_menu) = app.mainMenu() else {
        return;
    };
    let Some(app_menu) = main_menu.itemAtIndex(0).and_then(|item| item.submenu()) else {
        return;
    };
    if install_preferences_item(&app_menu, &target) {
        // AppKit retitles the application menu's Preferences item to the
        // system's current name for it when a main menu is installed, which
        // is how GNU's "Preferences..." reads "Settings…" on current
        // systems. Winit installed this menu before the item existed, and
        // AppKit ignores a menu that is already the main menu, so take it
        // out and install it again.
        app.setMainMenu(None);
        app.setMainMenu(Some(&main_menu));
    }
    for index in 0..app_menu.numberOfItems() {
        let Some(item) = app_menu.itemAtIndex(index) else {
            continue;
        };
        let action = item.action();
        if action == Some(sel!(neomacsQuit:)) {
            INSTALLED.with(|installed| installed.set(true));
            return;
        }
        if action != Some(sel!(terminate:)) {
            continue;
        }
        let target_object: Retained<AnyObject> = target.clone().into();
        // SAFETY: selector is defined above; main-thread TLS retains target.
        unsafe {
            item.setAction(Some(sel!(neomacsQuit:)));
            item.setTarget(Some(&target_object));
        }
        INSTALLED.with(|installed| installed.set(true));
        tracing::info!("AppKit Quit now posts ns-power-off");
        return;
    }
}
