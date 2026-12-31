//! Native application-menu layout, routing, durable queueing, and termination confirmation.

use crate::thread_comm::InputEvent;
use crossbeam_channel::{Sender, TrySendError};
use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The delegate's answer is independent of the semantic Quit input route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminationReply {
    Now,
    Cancel,
}

// These SDK values are kept scalar so the policy remains Linux-testable.
// The AppKit adapter asserts that its native constants have these values.
pub(super) const ALERT_FIRST_BUTTON_RETURN: isize = 1000;
pub(super) const TERMINATE_CANCEL_RAW: usize = 0;
pub(super) const TERMINATE_NOW_RAW: usize = 1;

pub(super) const fn alert_accepted(response: isize) -> bool {
    response == ALERT_FIRST_BUTTON_RETURN
}

pub(super) const fn native_reply(reply: TerminationReply) -> usize {
    match reply {
        TerminationReply::Now => TERMINATE_NOW_RAW,
        TerminationReply::Cancel => TERMINATE_CANCEL_RAW,
    }
}

/// GNU `applicationShouldTerminate:` asks only when ns-confirm-quit is non-nil
/// (nsterm.m:6628-6641). The AppKit adapter supplies the native alert itself.
pub(super) fn reply(confirm_enabled: bool, ask: impl FnOnce() -> bool) -> TerminationReply {
    if !confirm_enabled {
        return TerminationReply::Now;
    }
    if ask() {
        TerminationReply::Now
    } else {
        TerminationReply::Cancel
    }
}

/// Provenance extracted from the native event, independently of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuTrigger {
    CommandKeyDown,
    OtherKeyDown,
    NonKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuRoute {
    Keyboard,
    Native,
}

/// GNU forwards menu key equivalents to keyDown: without comparing characters
/// (nsmenu.m:519-525). A menu click or native Quit action posts KEY_NS_POWER_OFF
/// (nsterm.m:6588-6604), and a Preferences click posts KEY_NS_SHOW_PREFS
/// (nsterm.m:6375-6385). Caps Lock and input-layout text cannot change the route.
pub(super) fn route(trigger: MenuTrigger) -> MenuRoute {
    match trigger {
        MenuTrigger::CommandKeyDown => MenuRoute::Keyboard,
        MenuTrigger::OtherKeyDown | MenuTrigger::NonKey => MenuRoute::Native,
    }
}

/// Modifier mask for a macOS application-menu key equivalent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppMenuKeyModifiers {
    Command,
    CommandOption,
}

/// Key equivalent attached to a macOS application-menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AppMenuShortcut {
    pub(super) key: &'static str,
    pub(super) modifiers: AppMenuKeyModifiers,
}

/// Semantic action of a non-separator macOS application-menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppMenuAction {
    About,
    Preferences,
    ServicesSubmenu,
    Hide,
    HideOthers,
    Quit,
}

impl AppMenuAction {
    /// Title passed to AppKit when constructing the application menu.
    ///
    /// Matches GNU `src/nsterm.m:6070-6099` with the running application's
    /// process/bundle name substituted in `About`, `Hide`, and `Quit`.
    /// AppKit retitles `Preferences...` to the current OS label (`Settings…` on
    /// modern macOS) when `[NSApp setMainMenu:]` installs the menu.
    pub(super) fn title(self, app_name: &str) -> Cow<'static, str> {
        match self {
            Self::About => Cow::Owned(format!("About {app_name}")),
            Self::Preferences => Cow::Borrowed("Preferences..."),
            Self::ServicesSubmenu => Cow::Borrowed("Services"),
            Self::Hide => Cow::Owned(format!("Hide {app_name}")),
            Self::HideOthers => Cow::Borrowed("Hide Others"),
            Self::Quit => Cow::Owned(format!("Quit {app_name}")),
        }
    }
}

/// One entry in GNU's macOS application menu (`src/nsterm.m:6070-6099`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppMenuEntry {
    Separator,
    Item {
        action: AppMenuAction,
        shortcut: Option<AppMenuShortcut>,
    },
}

/// Canonical 10-entry GNU Emacs macOS application menu (`src/nsterm.m:6070-6099`):
/// 0: About <App>
/// 1: separator
/// 2: Preferences... (⌘,)
/// 3: separator
/// 4: Services (submenu)
/// 5: separator
/// 6: Hide <App> (⌘H)
/// 7: Hide Others (⌥⌘H)
/// 8: separator
/// 9: Quit <App> (⌘Q)
///
/// Owning this layout directly replaces patching winit's default menu, which
/// omits the separator after Services and adds an extra Show All item.
pub(super) const GNU_APP_MENU_LAYOUT: &[AppMenuEntry] = &[
    AppMenuEntry::Item {
        action: AppMenuAction::About,
        shortcut: None,
    },
    AppMenuEntry::Separator,
    AppMenuEntry::Item {
        action: AppMenuAction::Preferences,
        shortcut: Some(AppMenuShortcut {
            key: ",",
            modifiers: AppMenuKeyModifiers::Command,
        }),
    },
    AppMenuEntry::Separator,
    AppMenuEntry::Item {
        action: AppMenuAction::ServicesSubmenu,
        shortcut: None,
    },
    AppMenuEntry::Separator,
    AppMenuEntry::Item {
        action: AppMenuAction::Hide,
        shortcut: Some(AppMenuShortcut {
            key: "h",
            modifiers: AppMenuKeyModifiers::Command,
        }),
    },
    AppMenuEntry::Item {
        action: AppMenuAction::HideOthers,
        shortcut: Some(AppMenuShortcut {
            key: "h",
            modifiers: AppMenuKeyModifiers::CommandOption,
        }),
    },
    AppMenuEntry::Separator,
    AppMenuEntry::Item {
        action: AppMenuAction::Quit,
        shortcut: Some(AppMenuShortcut {
            key: "q",
            modifiers: AppMenuKeyModifiers::Command,
        }),
    },
];

/// Which live keyboard view receives the original command-key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardView {
    KeyWindow,
    MainWindow,
    SelectedFrame,
}

/// A temporarily inactive application can have neither a key nor main window.
/// GNU still forwards to its selected frame's view when one exists.
pub(super) fn select_keyboard_view(
    key_available: bool,
    main_available: bool,
    selected_available: bool,
) -> Option<KeyboardView> {
    if key_available {
        Some(KeyboardView::KeyWindow)
    } else if main_available {
        Some(KeyboardView::MainWindow)
    } else if selected_available {
        Some(KeyboardView::SelectedFrame)
    } else {
        None
    }
}

/// Semantic native application action queued to the Lisp input loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplicationAction {
    Quit,
    ShowPreferences,
}

impl ApplicationAction {
    pub(super) const fn into_input_event(self, emacs_frame_id: u64) -> InputEvent {
        match self {
            Self::Quit => InputEvent::ApplicationQuit { emacs_frame_id },
            Self::ShowPreferences => InputEvent::ApplicationShowPreferences { emacs_frame_id },
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Quit => "Quit",
            Self::ShowPreferences => "Preferences",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplicationRequestDelivery {
    Delivered,
    Deferred,
    Disconnected,
}

/// Coalesce one native application request while the bounded frontend queue has
/// no capacity, preserving the frame selected when the request was initiated
/// (`src/nsterm.m:6375-6385`). AppKit must never block; the event loop retries
/// after draining input (`thread_comm.rs`: both `ApplicationQuit` and
/// `ApplicationShowPreferences` are durable non-droppable events).
struct PendingApplicationRequest {
    action: ApplicationAction,
    pending_frame: Mutex<Option<u64>>,
}

impl PendingApplicationRequest {
    const fn new(action: ApplicationAction) -> Self {
        Self {
            action,
            pending_frame: Mutex::new(None),
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<u64>> {
        self.pending_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn is_pending(&self) -> bool {
        self.held().is_some()
    }

    fn send(&self, input: &Sender<InputEvent>, emacs_frame_id: u64) -> ApplicationRequestDelivery {
        let mut held = self.held();
        // Hold the slot lock across non-blocking `try_send` so a newer click
        // cannot overtake a deferred request after queue capacity returns:
        // if an earlier request is held, coalesce into it and attempt to
        // deliver that first captured frame instead.
        let frame_to_send = held.unwrap_or(emacs_frame_id);
        match input.try_send(self.action.into_input_event(frame_to_send)) {
            Ok(()) => {
                *held = None;
                ApplicationRequestDelivery::Delivered
            }
            Err(TrySendError::Full(_)) => {
                *held = Some(frame_to_send);
                ApplicationRequestDelivery::Deferred
            }
            Err(TrySendError::Disconnected(_)) => {
                *held = None;
                ApplicationRequestDelivery::Disconnected
            }
        }
    }

    fn retry(&self, input: &Sender<InputEvent>) -> Option<ApplicationRequestDelivery> {
        let mut held = self.held();
        let frame = (*held)?;
        Some(match input.try_send(self.action.into_input_event(frame)) {
            Ok(()) => {
                *held = None;
                ApplicationRequestDelivery::Delivered
            }
            Err(TrySendError::Full(_)) => ApplicationRequestDelivery::Deferred,
            Err(TrySendError::Disconnected(_)) => {
                *held = None;
                ApplicationRequestDelivery::Disconnected
            }
        })
    }
}

/// Durable retry slots for native application-menu actions that cannot block
/// the AppKit main thread.
pub(super) struct PendingApplicationRequests {
    quit: PendingApplicationRequest,
    show_preferences: PendingApplicationRequest,
}

impl PendingApplicationRequests {
    pub(super) const fn new() -> Self {
        Self {
            quit: PendingApplicationRequest::new(ApplicationAction::Quit),
            show_preferences: PendingApplicationRequest::new(ApplicationAction::ShowPreferences),
        }
    }

    fn slot(&self, action: ApplicationAction) -> &PendingApplicationRequest {
        match action {
            ApplicationAction::Quit => &self.quit,
            ApplicationAction::ShowPreferences => &self.show_preferences,
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.quit.is_pending() || self.show_preferences.is_pending()
    }

    pub(super) fn send(
        &self,
        action: ApplicationAction,
        input: &Sender<InputEvent>,
        emacs_frame_id: u64,
    ) -> ApplicationRequestDelivery {
        self.slot(action).send(input, emacs_frame_id)
    }

    pub(super) fn retry_all(
        &self,
        input: &Sender<InputEvent>,
    ) -> [(ApplicationAction, Option<ApplicationRequestDelivery>); 2] {
        [
            (ApplicationAction::Quit, self.quit.retry(input)),
            (
                ApplicationAction::ShowPreferences,
                self.show_preferences.retry(input),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_quit_queues_a_semantic_request_instead_of_super_q() {
        assert_eq!(ApplicationAction::Quit.label(), "Quit");
        assert_eq!(ApplicationAction::ShowPreferences.label(), "Preferences");
        let (tx, rx) = crossbeam_channel::bounded(1);
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::Quit, &tx, 0),
            ApplicationRequestDelivery::Delivered
        );
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationQuit { emacs_frame_id: 0 }
        ));
        assert!(!pending.is_pending());
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (ApplicationAction::ShowPreferences, None),
            ]
        );
    }

    #[test]
    fn preferences_carries_the_frame_selected_when_it_was_chosen() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 7),
            ApplicationRequestDelivery::Delivered
        );
        assert!(!pending.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 7 }
        ));
    }

    #[test]
    fn application_show_preferences_queues_and_retries_after_queue_capacity_returns() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 7),
            ApplicationRequestDelivery::Deferred
        );
        // A second click while one is held coalesces and keeps the first frame.
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 9),
            ApplicationRequestDelivery::Deferred
        );
        assert!(pending.is_pending());
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (
                    ApplicationAction::ShowPreferences,
                    Some(ApplicationRequestDelivery::Deferred)
                ),
            ]
        );
        assert!(pending.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::WindowClose { emacs_frame_id: 42 }
        ));
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (
                    ApplicationAction::ShowPreferences,
                    Some(ApplicationRequestDelivery::Delivered)
                ),
            ]
        );
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 7 }
        ));
        assert!(!pending.is_pending());
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (ApplicationAction::ShowPreferences, None),
            ]
        );
    }

    #[test]
    fn preferences_click_after_capacity_returns_does_not_overtake_deferred_frame() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 7),
            ApplicationRequestDelivery::Deferred
        );
        // Queue drains before `retry_all` runs, then a second click arrives on frame 9.
        let _ = rx.recv().unwrap();
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 9),
            ApplicationRequestDelivery::Delivered
        );
        assert!(!pending.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 7 }
        ));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (ApplicationAction::ShowPreferences, None),
            ]
        );
    }

    #[test]
    fn application_quit_retries_after_queue_capacity_returns() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::Quit, &tx, 0),
            ApplicationRequestDelivery::Deferred
        );
        assert!(pending.is_pending());
        assert_eq!(
            pending.retry_all(&tx),
            [
                (
                    ApplicationAction::Quit,
                    Some(ApplicationRequestDelivery::Deferred)
                ),
                (ApplicationAction::ShowPreferences, None),
            ]
        );
        assert!(pending.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::WindowClose { emacs_frame_id: 42 }
        ));
        assert_eq!(
            pending.retry_all(&tx),
            [
                (
                    ApplicationAction::Quit,
                    Some(ApplicationRequestDelivery::Delivered)
                ),
                (ApplicationAction::ShowPreferences, None),
            ]
        );
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationQuit { emacs_frame_id: 0 }
        ));
        assert!(!pending.is_pending());
    }

    #[test]
    fn deferred_quit_and_preferences_both_drain_independently() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 11),
            ApplicationRequestDelivery::Deferred
        );
        assert_eq!(
            pending.send(ApplicationAction::Quit, &tx, 0),
            ApplicationRequestDelivery::Deferred
        );
        assert!(pending.is_pending());

        // Free one slot: Quit delivers first, Preferences stays deferred.
        let _ = rx.recv().unwrap();
        assert_eq!(
            pending.retry_all(&tx),
            [
                (
                    ApplicationAction::Quit,
                    Some(ApplicationRequestDelivery::Delivered)
                ),
                (
                    ApplicationAction::ShowPreferences,
                    Some(ApplicationRequestDelivery::Deferred)
                ),
            ]
        );
        assert!(pending.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationQuit { emacs_frame_id: 0 }
        ));

        // Free the slot again: Preferences delivers next with its captured frame.
        assert_eq!(
            pending.retry_all(&tx),
            [
                (ApplicationAction::Quit, None),
                (
                    ApplicationAction::ShowPreferences,
                    Some(ApplicationRequestDelivery::Delivered)
                ),
            ]
        );
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 11 }
        ));
        assert!(!pending.is_pending());
    }

    #[test]
    fn disconnected_application_requests_do_not_keep_retrying() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let pending = PendingApplicationRequests::new();
        assert_eq!(
            pending.send(ApplicationAction::Quit, &tx, 0),
            ApplicationRequestDelivery::Deferred
        );
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 7),
            ApplicationRequestDelivery::Deferred
        );
        drop(rx);
        assert_eq!(
            pending.retry_all(&tx),
            [
                (
                    ApplicationAction::Quit,
                    Some(ApplicationRequestDelivery::Disconnected)
                ),
                (
                    ApplicationAction::ShowPreferences,
                    Some(ApplicationRequestDelivery::Disconnected)
                ),
            ]
        );
        assert!(!pending.is_pending());
        assert_eq!(
            pending.send(ApplicationAction::Quit, &tx, 0),
            ApplicationRequestDelivery::Disconnected
        );
        assert_eq!(
            pending.send(ApplicationAction::ShowPreferences, &tx, 7),
            ApplicationRequestDelivery::Disconnected
        );
    }

    #[test]
    fn native_quit_confirmation_disabled_does_not_ask() {
        assert_eq!(
            reply(false, || panic!(
                "nil ns-confirm-quit must not open an alert"
            )),
            TerminationReply::Now
        );
    }

    #[test]
    fn native_quit_confirmation_enabled_asks_once_and_maps_answer() {
        use std::cell::Cell;

        for (accepted, expected) in [
            (true, TerminationReply::Now),
            (false, TerminationReply::Cancel),
        ] {
            let calls = Cell::new(0);
            let actual = reply(true, || {
                calls.set(calls.get() + 1);
                accepted
            });
            assert_eq!(actual, expected);
            assert_eq!(calls.get(), 1, "one native confirmation per request");
        }
    }

    #[test]
    fn menu_quit_capslock_and_non_latin_command_keydown_stays_keyboard() {
        // Caps Lock Q, a non-Latin character, and Command-QWERTY all carry
        // Command+KeyDown provenance. Characters are intentionally absent
        // from the policy input: GNU forwards the original native event.
        assert_eq!(route(MenuTrigger::CommandKeyDown), MenuRoute::Keyboard);
    }

    #[test]
    fn menu_quit_non_command_keydown_and_non_key_actions_request_application_quit() {
        assert_eq!(route(MenuTrigger::OtherKeyDown), MenuRoute::Native);
        assert_eq!(route(MenuTrigger::NonKey), MenuRoute::Native);
    }

    #[test]
    fn gnu_app_menu_layout_matches_nsterm_exact_ten_entries() {
        // GNU src/nsterm.m:6070-6099:
        // 0: About <App>
        // 1: separator
        // 2: Preferences... (⌘,)
        // 3: separator
        // 4: Services (submenu)
        // 5: separator
        // 6: Hide <App> (⌘H)
        // 7: Hide Others (⌥⌘H)
        // 8: separator
        // 9: Quit <App> (⌘Q)
        assert_eq!(GNU_APP_MENU_LAYOUT.len(), 10);
        let rendered: Vec<(Option<String>, Option<AppMenuShortcut>)> = GNU_APP_MENU_LAYOUT
            .iter()
            .map(|entry| match entry {
                AppMenuEntry::Separator => (None, None),
                AppMenuEntry::Item { action, shortcut } => {
                    (Some(action.title("Neomacs").into_owned()), *shortcut)
                }
            })
            .collect();
        assert_eq!(
            rendered,
            vec![
                (Some("About Neomacs".to_owned()), None),
                (None, None),
                (
                    Some("Preferences...".to_owned()),
                    Some(AppMenuShortcut {
                        key: ",",
                        modifiers: AppMenuKeyModifiers::Command,
                    }),
                ),
                (None, None),
                (Some("Services".to_owned()), None),
                (None, None),
                (
                    Some("Hide Neomacs".to_owned()),
                    Some(AppMenuShortcut {
                        key: "h",
                        modifiers: AppMenuKeyModifiers::Command,
                    }),
                ),
                (
                    Some("Hide Others".to_owned()),
                    Some(AppMenuShortcut {
                        key: "h",
                        modifiers: AppMenuKeyModifiers::CommandOption,
                    }),
                ),
                (None, None),
                (
                    Some("Quit Neomacs".to_owned()),
                    Some(AppMenuShortcut {
                        key: "q",
                        modifiers: AppMenuKeyModifiers::Command,
                    }),
                ),
            ]
        );
    }

    #[test]
    fn command_keydown_prefers_key_then_main_then_selected_frame_view() {
        for (available, expected) in [
            ((true, true, true), Some(KeyboardView::KeyWindow)),
            ((false, true, true), Some(KeyboardView::MainWindow)),
            ((false, false, true), Some(KeyboardView::SelectedFrame)),
        ] {
            assert_eq!(
                select_keyboard_view(available.0, available.1, available.2),
                expected
            );
        }
    }

    #[test]
    fn command_keydown_without_any_frame_view_is_consumed_without_quitting() {
        assert_eq!(route(MenuTrigger::CommandKeyDown), MenuRoute::Keyboard);
        assert_eq!(select_keyboard_view(false, false, false), None);
    }

    #[test]
    fn native_quit_confirmation_accepts_only_the_first_button() {
        assert!(alert_accepted(1000));
        for response in [1001, 1002, 0, -1000, -1001] {
            assert!(!alert_accepted(response));
        }
    }

    #[test]
    fn native_quit_confirmation_reply_matches_gnu() {
        assert_eq!(native_reply(TerminationReply::Cancel), 0);
        assert_eq!(native_reply(TerminationReply::Now), 1);
    }
}
