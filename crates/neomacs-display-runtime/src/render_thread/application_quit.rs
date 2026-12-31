//! Native Quit routing and native termination confirmation are separate policies.

use crate::thread_comm::InputEvent;
use crossbeam_channel::{Sender, TrySendError};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// One item this backend adds to the application menu winit built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppMenuInsertion {
    Preferences,
    Separator,
}

/// Where Preferences goes, as the first index and the items inserted from it.
///
/// GNU's application menu begins About, separator, Preferences, separator,
/// Services (nsterm.m:6070-6084). Winit's begins About, separator, Services,
/// so Preferences and one separator follow the separator it already has. A
/// menu without that separator, or without About, still gets a Preferences
/// item that is set apart from its neighbors.
pub(super) fn preferences_insertions(
    about_index: Option<usize>,
    separator_follows_about: bool,
) -> (usize, &'static [AppMenuInsertion]) {
    use AppMenuInsertion::{Preferences, Separator};
    match (about_index, separator_follows_about) {
        (Some(about), true) => (about + 2, &[Preferences, Separator]),
        (Some(about), false) => (about + 1, &[Separator, Preferences, Separator]),
        (None, _) => (0, &[Preferences, Separator]),
    }
}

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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MenuDelivery {
    Delivered,
    Deferred,
    Disconnected,
}

/// Coalesce a request while the bounded frontend queue has no capacity.
/// AppKit must never block; the event loop retries after draining input.
pub(super) struct PendingApplicationQuit {
    pending: AtomicBool,
}

impl PendingApplicationQuit {
    pub(super) const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// GNU's native terminate: always posts a semantic application request;
    /// it neither consults key bindings nor runs the delegate's confirmation.
    pub(super) fn native_terminate(&self, input: &Sender<InputEvent>) -> MenuDelivery {
        match input.try_send(InputEvent::ApplicationQuit { emacs_frame_id: 0 }) {
            Ok(()) => MenuDelivery::Delivered,
            Err(TrySendError::Full(_)) => {
                self.pending.store(true, Ordering::Release);
                MenuDelivery::Deferred
            }
            Err(TrySendError::Disconnected(_)) => MenuDelivery::Disconnected,
        }
    }

    pub(super) fn retry(&self, input: &Sender<InputEvent>) -> Option<MenuDelivery> {
        self.pending
            .swap(false, Ordering::AcqRel)
            .then(|| self.native_terminate(input))
    }
}

/// A Preferences request the bounded frontend queue could not take, kept with
/// the frame that was selected when the item was chosen (GNU's
/// `showPreferencesWindow:` stores `SELECTED_FRAME ()` in the event,
/// `src/nsterm.m:6377`).  Requests made while one is held coalesce into it.
pub(super) struct PendingShowPreferences {
    frame: Mutex<Option<u64>>,
}

impl PendingShowPreferences {
    pub(super) const fn new() -> Self {
        Self {
            frame: Mutex::new(None),
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<u64>> {
        self.frame.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn is_pending(&self) -> bool {
        self.held().is_some()
    }

    pub(super) fn show(&self, input: &Sender<InputEvent>, emacs_frame_id: u64) -> MenuDelivery {
        match input.try_send(InputEvent::ApplicationShowPreferences { emacs_frame_id }) {
            Ok(()) => MenuDelivery::Delivered,
            Err(TrySendError::Full(_)) => {
                self.held().get_or_insert(emacs_frame_id);
                MenuDelivery::Deferred
            }
            Err(TrySendError::Disconnected(_)) => MenuDelivery::Disconnected,
        }
    }

    pub(super) fn retry(&self, input: &Sender<InputEvent>) -> Option<MenuDelivery> {
        let frame = self.held().take()?;
        Some(self.show(input, frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_carries_the_frame_selected_when_it_was_chosen() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let preferences = PendingShowPreferences::new();
        assert_eq!(preferences.show(&tx, 7), MenuDelivery::Delivered);
        assert!(!preferences.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 7 }
        ));
    }

    #[test]
    fn preferences_on_a_full_queue_is_kept_and_delivered_after_it_drains() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowFocus {
            focused: true,
            emacs_frame_id: 1,
        })
        .unwrap();
        let preferences = PendingShowPreferences::new();
        assert_eq!(preferences.show(&tx, 7), MenuDelivery::Deferred);
        // A second click while one is held coalesces and keeps the first frame.
        assert_eq!(preferences.show(&tx, 9), MenuDelivery::Deferred);
        assert!(preferences.is_pending());
        // Still full: the request stays held.
        assert_eq!(preferences.retry(&tx), Some(MenuDelivery::Deferred));
        assert!(preferences.is_pending());

        rx.recv().unwrap();
        assert_eq!(preferences.retry(&tx), Some(MenuDelivery::Delivered));
        assert!(!preferences.is_pending());
        assert_eq!(preferences.retry(&tx), None);
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationShowPreferences { emacs_frame_id: 7 }
        ));
    }

    #[test]
    fn preferences_on_a_disconnected_queue_holds_nothing() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        drop(rx);
        let preferences = PendingShowPreferences::new();
        assert_eq!(preferences.show(&tx, 7), MenuDelivery::Disconnected);
        assert!(!preferences.is_pending());
    }

    #[test]
    fn application_quit_queues_a_semantic_request_instead_of_super_q() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let quit = PendingApplicationQuit::new();
        assert_eq!(quit.native_terminate(&tx), MenuDelivery::Delivered);
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationQuit { emacs_frame_id: 0 }
        ));
        assert!(!quit.is_pending());
        assert_eq!(quit.retry(&tx), None);
    }

    #[test]
    fn application_quit_retries_after_queue_capacity_returns() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let quit = PendingApplicationQuit::new();
        assert_eq!(quit.native_terminate(&tx), MenuDelivery::Deferred);
        assert!(quit.is_pending());
        assert_eq!(quit.retry(&tx), Some(MenuDelivery::Deferred));
        assert!(quit.is_pending());
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::WindowClose { emacs_frame_id: 42 }
        ));
        assert_eq!(quit.retry(&tx), Some(MenuDelivery::Delivered));
        assert!(matches!(
            rx.recv().unwrap(),
            InputEvent::ApplicationQuit { emacs_frame_id: 0 }
        ));
        assert!(!quit.is_pending());
        assert_eq!(quit.retry(&tx), None);
    }

    #[test]
    fn disconnected_application_quit_does_not_keep_retrying() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(InputEvent::WindowClose { emacs_frame_id: 42 })
            .unwrap();
        let quit = PendingApplicationQuit::new();
        assert_eq!(quit.native_terminate(&tx), MenuDelivery::Deferred);
        drop(rx);
        assert_eq!(quit.retry(&tx), Some(MenuDelivery::Disconnected));
        assert!(!quit.is_pending());
        assert_eq!(quit.native_terminate(&tx), MenuDelivery::Disconnected);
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
    fn preferences_follows_about_and_its_separator_as_in_gnu() {
        use AppMenuInsertion::{Preferences, Separator};
        // Winit: About, separator, Services. GNU (nsterm.m:6070-6084):
        // About, separator, Preferences, separator, Services.
        assert_eq!(
            preferences_insertions(Some(0), true),
            (2, &[Preferences, Separator][..])
        );
    }

    #[test]
    fn preferences_is_set_apart_when_the_menu_is_not_winits() {
        use AppMenuInsertion::{Preferences, Separator};
        assert_eq!(
            preferences_insertions(Some(0), false),
            (1, &[Separator, Preferences, Separator][..])
        );
        assert_eq!(
            preferences_insertions(Some(3), true),
            (5, &[Preferences, Separator][..])
        );
        for separator_follows_about in [false, true] {
            assert_eq!(
                preferences_insertions(None, separator_follows_about),
                (0, &[Preferences, Separator][..])
            );
        }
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
