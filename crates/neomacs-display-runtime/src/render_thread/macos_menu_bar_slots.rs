//! Typed per-slot fill state for the macOS native global `NSMenu` bar
//! (GNU `EmacsMenu.needsUpdate`, `src/nsmenu.m:374-404, 505-511, 595, 726`).
//!
//! Kept platform-independent so its state transitions are unit-tested on every
//! host, while `macos_menu_bar.rs` drives AppKit `[NSApp mainMenu]` from it.

use crate::thread_comm::{ClipboardCommand, HeldCommandClass, RenderCommand};
use crossbeam_channel::{Receiver, TryRecvError};
#[cfg(test)]
use neomacs_display_protocol::menu::NativeMenuBarPane;
use neomacs_display_protocol::menu::{
    MenuBarGeneration, NativeMenuBarHeading, NativeMenuBarItem, NativeMenuBarSnapshot,
    NativeMenuBarUpdate,
};
use neovm_display_identity::FrameId;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Fill state of one top-level `EmacsMenu` slot in `[NSApp mainMenu]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuSlotFill {
    /// A recompute (`update_menu_bar` / shallow snapshot) invalidated the slot;
    /// the next `menuNeedsUpdate:` must run a deep fill across all stale slots.
    Stale,
    /// Populated by a deep snapshot at this dispatch generation.
    Filled(MenuBarGeneration),
}

/// One top-level slot in the macOS native menu bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuSlot {
    pub(super) key: String,
    pub(super) title: String,
    pub(super) items: Vec<NativeMenuBarItem>,
    pub(super) fill: MenuSlotFill,
}

/// Last deep-filled items for one pane key, retained with their original
/// `(generation, frame_id, pane_key)` strictly for busy-timeout fallback when
/// the evaluator is executing long Lisp beyond `MENU_REFRESH_TIMEOUT`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CachedPaneItems {
    pub(super) generation: MenuBarGeneration,
    pub(super) frame_id: FrameId,
    pub(super) pane_key: String,
    pub(super) items: Vec<NativeMenuBarItem>,
}

/// Self-contained AppKit sync instruction produced by
/// [`MenuBarSlotState::apply_snapshot`] so `macos_menu_bar.rs` can release its
/// `RefCell` borrow before mutating `[NSApp mainMenu]`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MenuBarSyncPlan {
    /// Disable/clear all Emacs top-level slots.
    Clear {
        generation: MenuBarGeneration,
        frame_id: FrameId,
    },
    /// Shallow recompute: reconcile top-level slot headings and clear every
    /// submenu (`removeAllItems`).
    RebuildShallow {
        generation: MenuBarGeneration,
        frame_id: FrameId,
        headings: Vec<NativeMenuBarHeading>,
    },
    /// Deep fill: the Emacs top-level slots become exactly `slots`, in order
    /// and under their titles, each submenu populated. Items carry the stamp
    /// `generation` / `frame_id`.
    Deep {
        generation: MenuBarGeneration,
        frame_id: FrameId,
        slots: Vec<MenuSlot>,
    },
}

impl MenuBarSyncPlan {
    /// Every plan names the snapshot it came from, so a plan that waited for
    /// an open menu can be compared with the newest applied bar (R3-B1).
    pub(super) fn generation(&self) -> MenuBarGeneration {
        match self {
            Self::Clear { generation, .. }
            | Self::RebuildShallow { generation, .. }
            | Self::Deep { generation, .. } => *generation,
        }
    }

    /// Whether applying this plan empties the Emacs submenus: a recompute
    /// marks every slot stale and a cleared bar removes them. Those are the
    /// plans an open menu must not receive.
    pub(super) fn is_recompute(&self) -> bool {
        matches!(self, Self::Clear { .. } | Self::RebuildShallow { .. })
    }
}

/// An open `NSMenu`'s identity: its object address, stable for the object's
/// life and never reused while it is alive. A newtype so the session cannot
/// confuse an identity with a depth or a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MenuIdentity(usize);

impl MenuIdentity {
    pub(super) const fn new(raw: usize) -> Self {
        Self(raw)
    }
}

/// What `menuDidClose:` did to the session.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TrackingClose {
    /// An inner menu closed; the session continues.
    InnerClosed,
    /// The outermost menu closed: the session ended, and this is the
    /// recompute plan that waited for it, if any.
    OuterClosed(Option<MenuBarSyncPlan>),
    /// No menu was open. AppKit reported a close without its open (or a
    /// repeat): nothing changes, and the caller logs it.
    Unbalanced,
}

/// An AppKit menu tracking session (GH #983 N2).
///
/// While AppKit tracks a menu the user is reading it. GNU runs no Lisp
/// redisplay while NS menu tracking holds the run loop, so its open menu
/// never changes under the user; here the render loop does turn inside the
/// tracking loop, so a recompute plan that arrives meanwhile is held in one
/// slot (the latest plan wins; it is not a queue) and handed over when the
/// outermost menu closes. A deep fill is applied at once: it is what the
/// user is about to see.
///
/// Open menus are kept as identities, outermost first. Closing a menu closes
/// the menus opened inside it, and the count is the list's length, so it can
/// neither drift nor underflow.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct MenuTrackingSession {
    open: Vec<MenuIdentity>,
    held: Option<MenuBarSyncPlan>,
}

impl MenuTrackingSession {
    /// `menuWillOpen:` for the menu with this identity.
    pub(super) fn menu_will_open(&mut self, menu: MenuIdentity) {
        self.open.push(menu);
    }

    /// `menuDidClose:` for the menu with this identity.
    pub(super) fn menu_did_close(&mut self, menu: MenuIdentity) -> TrackingClose {
        let Some(position) = self.open.iter().position(|open| *open == menu) else {
            return TrackingClose::Unbalanced;
        };
        self.open.truncate(position);
        if self.is_open() {
            TrackingClose::InnerClosed
        } else {
            TrackingClose::OuterClosed(self.held.take())
        }
    }

    pub(super) fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    /// Hold a recompute plan until the outermost menu closes. The latest plan
    /// wins: a plan describes the whole bar, so an older one is subsumed.
    pub(super) fn hold(&mut self, plan: MenuBarSyncPlan) {
        self.held = Some(plan);
    }
}

/// Pure typed state of the macOS global menu bar's slots.
#[derive(Debug)]
pub(super) struct MenuBarSlotState {
    pub(super) generation: MenuBarGeneration,
    pub(super) frame_id: FrameId,
    pub(super) enabled: bool,
    pub(super) slots: Vec<MenuSlot>,
    cached_pane_items: HashMap<String, CachedPaneItems>,
    /// The generation of the items on display in `[NSApp mainMenu]`, set by a
    /// deep fill and cleared by a plan that removes them. The evaluator keeps
    /// that generation's table until told (GH #983 N2).
    displayed: Option<MenuBarGeneration>,
}

impl Default for MenuBarSlotState {
    fn default() -> Self {
        Self {
            generation: MenuBarGeneration::ZERO,
            frame_id: FrameId(0),
            enabled: false,
            slots: Vec::new(),
            cached_pane_items: HashMap::new(),
            displayed: None,
        }
    }
}

impl MenuBarSlotState {
    /// Apply a shallow or deep [`NativeMenuBarSnapshot`].
    ///
    /// - Rejects any snapshot whose [`MenuBarGeneration`] is older than
    ///   `self.generation` by construction (F2), returning `None`.
    /// - `Shallow(headings)` establishes the ordered slot list and marks every
    ///   slot [`MenuSlotFill::Stale`].
    /// - `Deep(panes)` establishes the slot list again from the answer itself:
    ///   keys, titles and items, every slot [`MenuSlotFill::Filled`] at the
    ///   answer's generation. This is GNU's deep pass, which "retitles and
    ///   refills EVERY slot by index and removes extras" (`ns_update_menubar`,
    ///   `src/nsmenu.m:374-404`) from the list it has just re-derived. A deep
    ///   answer newer than the published slots (a recompute queued behind it)
    ///   therefore can never leave a stale heading in place.
    pub(super) fn apply_snapshot(
        &mut self,
        snapshot: &NativeMenuBarSnapshot,
    ) -> Option<MenuBarSyncPlan> {
        if snapshot.generation < self.generation {
            return None;
        }

        let same_frame = self.frame_id == snapshot.frame_id;
        if !same_frame || !snapshot.enabled {
            self.cached_pane_items.clear();
        }
        self.generation = snapshot.generation;
        self.frame_id = snapshot.frame_id;
        self.enabled = snapshot.enabled;

        if !snapshot.enabled {
            self.slots.clear();
            return Some(MenuBarSyncPlan::Clear {
                generation: snapshot.generation,
                frame_id: snapshot.frame_id,
            });
        }

        match &snapshot.update {
            NativeMenuBarUpdate::Shallow(headings) => {
                if headings.is_empty() {
                    self.slots.clear();
                    return Some(MenuBarSyncPlan::Clear {
                        generation: snapshot.generation,
                        frame_id: snapshot.frame_id,
                    });
                }
                let prev_keys: Vec<String> =
                    self.slots.iter().map(|slot| slot.key.clone()).collect();
                let mut next_slots = Vec::with_capacity(headings.len());
                for (idx, heading) in headings.iter().enumerate() {
                    let slot_identity_changed = prev_keys
                        .get(idx)
                        .is_some_and(|prev_key| prev_key != &heading.key);
                    if slot_identity_changed {
                        self.cached_pane_items.remove(&heading.key);
                        if let Some(prev_key) = prev_keys.get(idx) {
                            self.cached_pane_items.remove(prev_key);
                        }
                    }
                    next_slots.push(MenuSlot {
                        key: heading.key.clone(),
                        title: heading.title.clone(),
                        items: Vec::new(),
                        fill: MenuSlotFill::Stale,
                    });
                }
                self.slots = next_slots;
                Some(MenuBarSyncPlan::RebuildShallow {
                    generation: snapshot.generation,
                    frame_id: snapshot.frame_id,
                    headings: headings.clone(),
                })
            }
            NativeMenuBarUpdate::Deep(panes) => {
                if panes.is_empty() {
                    // The deep pass found no menu-bar items: there is no bar.
                    // No slot is marked filled from an empty answer.
                    self.cached_pane_items.clear();
                    self.slots.clear();
                    return Some(MenuBarSyncPlan::Clear {
                        generation: snapshot.generation,
                        frame_id: snapshot.frame_id,
                    });
                }

                let mut next_slots = Vec::with_capacity(panes.len());
                for pane in panes {
                    self.cached_pane_items.insert(
                        pane.key.clone(),
                        CachedPaneItems {
                            generation: snapshot.generation,
                            frame_id: snapshot.frame_id,
                            pane_key: pane.key.clone(),
                            items: pane.items.clone(),
                        },
                    );
                    next_slots.push(MenuSlot {
                        key: pane.key.clone(),
                        title: pane.title.clone(),
                        items: pane.items.clone(),
                        fill: MenuSlotFill::Filled(snapshot.generation),
                    });
                }
                self.slots = next_slots;
                Some(MenuBarSyncPlan::Deep {
                    generation: snapshot.generation,
                    frame_id: snapshot.frame_id,
                    slots: self.slots.clone(),
                })
            }
        }
    }

    /// Record that `plan` is being applied to `[NSApp mainMenu]` right now.
    /// Returns the generation whose items the plan removed, if any: that is
    /// the moment the evaluator may forget their table.
    pub(super) fn note_plan_applied(
        &mut self,
        plan: &MenuBarSyncPlan,
    ) -> Option<MenuBarGeneration> {
        match plan {
            MenuBarSyncPlan::Deep { generation, .. } => {
                self.displayed = Some(*generation);
                None
            }
            MenuBarSyncPlan::RebuildShallow { .. } | MenuBarSyncPlan::Clear { .. } => {
                self.displayed.take()
            }
        }
    }

    /// Whether a plan that waited for an open menu is still the plan this
    /// slot state is waiting for.
    ///
    /// The state's `generation` advances with every accepted snapshot, even
    /// when its plan is held. A later deep fill therefore leaves a held
    /// recompute stamped below the bar that is now on display. Applying it
    /// would empty every submenu while the slots still say Filled, and the
    /// next `menuNeedsUpdate:` would return early (GH #983 R3-B1). One rule,
    /// owned here: a held plan older than the newest applied snapshot is
    /// dropped; one stamped for that snapshot is still current.
    pub(super) fn held_plan_is_current(&self, plan: &MenuBarSyncPlan) -> bool {
        plan.generation() >= self.generation
    }

    /// True when the bar is active and at least one `EmacsMenu` slot is
    /// [`MenuSlotFill::Stale`], mirroring GNU `EmacsMenu.needsUpdate`
    /// (`src/nsmenu.m:505-511`).
    pub(super) fn needs_deep_fill(&self) -> bool {
        self.enabled
            && !self.slots.is_empty()
            && self
                .slots
                .iter()
                .any(|slot| matches!(slot.fill, MenuSlotFill::Stale))
    }

    /// Look up the busy-timeout fallback items for the slot currently titled
    /// `title`, if any.
    pub(super) fn fallback_cached_for_title(&self, title: &str) -> Option<CachedPaneItems> {
        let key = self
            .slots
            .iter()
            .find(|slot| slot.title == title)
            .map(|slot| slot.key.as_str())?;
        self.cached_pane_items.get(key).cloned()
    }

    /// Sync plan for replaying a snapshot that arrived before `install()`.
    #[cfg(target_os = "macos")]
    pub(super) fn pending_sync_plan(&self) -> Option<MenuBarSyncPlan> {
        if self.generation.is_zero() {
            return None;
        }
        if !self.enabled || self.slots.is_empty() {
            return Some(MenuBarSyncPlan::Clear {
                generation: self.generation,
                frame_id: self.frame_id,
            });
        }
        if self
            .slots
            .iter()
            .any(|slot| matches!(slot.fill, MenuSlotFill::Stale))
        {
            Some(MenuBarSyncPlan::RebuildShallow {
                generation: self.generation,
                frame_id: self.frame_id,
                headings: self
                    .slots
                    .iter()
                    .map(|slot| NativeMenuBarHeading {
                        key: slot.key.clone(),
                        title: slot.title.clone(),
                    })
                    .collect(),
            })
        } else {
            Some(MenuBarSyncPlan::Deep {
                generation: self.generation,
                frame_id: self.frame_id,
                slots: self.slots.clone(),
            })
        }
    }
}

/// How the `menuNeedsUpdate:` wait for the evaluator's deep fill ended.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeepReply {
    /// The evaluator answered with a deep snapshot.
    Filled(NativeMenuBarSnapshot),
    /// The evaluator left a menu-bar hook by a throw. It answers nothing and
    /// drops the reply sender; the channel reports that as a disconnect, which
    /// this wait observes at once. The slots stay [`MenuSlotFill::Stale`].
    Aborted,
    /// Neither an answer nor a disconnect within the backstop: the evaluator
    /// is busy in long Lisp.
    TimedOut,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct HeldMenuFillPump<'a> {
    cmd_rx: &'a Receiver<RenderCommand>,
    deferred: &'a mut VecDeque<RenderCommand>,
    service_clipboard: &'a mut dyn FnMut(ClipboardCommand),
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn dispatch_held_command(
    command: RenderCommand,
    cmd_rx: &Receiver<RenderCommand>,
    service_clipboard: &mut dyn FnMut(ClipboardCommand),
    deferred: &mut VecDeque<RenderCommand>,
) {
    match command.classify_while_held() {
        HeldCommandClass::Serviced(clipboard) => service_clipboard(clipboard),
        HeldCommandClass::MainThreadTask(task) => {
            let mut pump = HeldMenuFillPump {
                cmd_rx,
                deferred,
                service_clipboard,
            };
            task.run(&mut pump);
        }
        #[cfg(target_os = "macos")]
        HeldCommandClass::NsRunAppleScript { source, reply } => {
            crate::platform::macos::applescript::serve(&source, &reply);
        }
        #[cfg(target_os = "macos")]
        HeldCommandClass::NsPerformService {
            service,
            text,
            reply,
        } => {
            crate::render_thread::macos_services::serve(&service, text.as_deref(), &reply);
        }
        HeldCommandClass::WakePump => {}
        HeldCommandClass::Deferred(command) => deferred.push_back(command),
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn wait_for_reply_after_cmd_disconnect(
    reply_rx: &Receiver<NativeMenuBarSnapshot>,
    deadline: Instant,
) -> DeepReply {
    // The render thread's command channel is gone (shutdown):
    // only the reply can still end the wait.
    match reply_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(snapshot) => DeepReply::Filled(snapshot),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => DeepReply::Aborted,
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => DeepReply::TimedOut,
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl neomacs_display_protocol::MainThreadPump for HeldMenuFillPump<'_> {
    fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool) {
        while !is_ready() {
            let cmd = match self.cmd_rx.try_recv() {
                Ok(cmd) => cmd,
                Err(TryRecvError::Empty) => {
                    if is_ready() {
                        break;
                    }
                    match self.cmd_rx.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => break,
                    }
                }
                Err(TryRecvError::Disconnected) => break,
            };
            dispatch_held_command(cmd, self.cmd_rx, self.service_clipboard, self.deferred);
        }
    }
}

/// Wait for the evaluator's deep fill while the evaluator may need the
/// clipboard worker or cooperative main-thread execution.
///
/// [`HeldCommandClass::Serviced`] clipboard commands and
/// [`HeldCommandClass::MainThreadTask`]s are serviced immediately; every other
/// command taken off `cmd_rx` is pushed on `deferred` in arrival order for
/// `RenderApp::process_commands` to run before reading new channel items.
/// Nothing is discarded or answered on the evaluator's behalf. `backstop`
/// bounds a hang only: an answer or an abort ends the wait as soon as it
/// happens.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn wait_for_deep_fill(
    reply_rx: &Receiver<NativeMenuBarSnapshot>,
    cmd_rx: &Receiver<RenderCommand>,
    service_clipboard: &mut dyn FnMut(ClipboardCommand),
    deferred: &mut VecDeque<RenderCommand>,
    backstop: Duration,
) -> DeepReply {
    #[cfg(target_os = "macos")]
    let _cmd_rx_hold = super::macos_main_thread::CmdRxHoldGuard::enter();
    let deadline = Instant::now() + backstop;
    loop {
        // Commands already queued are classified before the reply is looked
        // at, so their order relative to each other survives whichever of the
        // two channels is seen ready first.
        loop {
            match cmd_rx.try_recv() {
                Ok(command) => {
                    dispatch_held_command(command, cmd_rx, service_clipboard, deferred);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return wait_for_reply_after_cmd_disconnect(reply_rx, deadline);
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return DeepReply::TimedOut;
        }
        crossbeam_channel::select! {
            recv(reply_rx) -> answer => {
                return match answer {
                    Ok(snapshot) => DeepReply::Filled(snapshot),
                    Err(_) => DeepReply::Aborted,
                };
            }
            recv(cmd_rx) -> cmd_res => match cmd_res {
                Ok(command) => {
                    dispatch_held_command(command, cmd_rx, service_clipboard, deferred);
                }
                Err(_) => {
                    return wait_for_reply_after_cmd_disconnect(reply_rx, deadline);
                }
            },
            default(remaining) => return DeepReply::TimedOut,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_comm::{
        AssetCommand, ClipboardCommand, ClipboardSelection, HeldCommandClass, LifecycleCommand,
        RenderCommand, VideoSessionCommand, WindowCommand,
    };
    use neomacs_display_protocol::menu::{MenuCheckState, NativeMenuBarItemKind};
    use neomacs_display_protocol::{NsFilePanelKind, NsFilePanelRequest};
    use std::time::Duration;

    fn action(id: u32, label: &str) -> NativeMenuBarItem {
        NativeMenuBarItem {
            id,
            label: label.to_owned(),
            shortcut: None,
            help: None,
            enabled: true,
            check_state: MenuCheckState::Off,
            kind: NativeMenuBarItemKind::Action,
        }
    }

    fn shallow(generation: u64, frame_id: u64, panes: &[(&str, &str)]) -> NativeMenuBarSnapshot {
        NativeMenuBarSnapshot {
            generation: MenuBarGeneration::from_test_index(generation),
            frame_id: FrameId(frame_id),
            enabled: true,
            update: NativeMenuBarUpdate::Shallow(
                panes
                    .iter()
                    .map(|(k, t)| NativeMenuBarHeading {
                        key: (*k).to_owned(),
                        title: (*t).to_owned(),
                    })
                    .collect(),
            ),
        }
    }

    fn deep(
        generation: u64,
        frame_id: u64,
        panes: &[(&str, &str, Vec<NativeMenuBarItem>)],
    ) -> NativeMenuBarSnapshot {
        NativeMenuBarSnapshot {
            generation: MenuBarGeneration::from_test_index(generation),
            frame_id: FrameId(frame_id),
            enabled: true,
            update: NativeMenuBarUpdate::Deep(
                panes
                    .iter()
                    .map(|(k, t, items)| NativeMenuBarPane {
                        key: (*k).to_owned(),
                        title: (*t).to_owned(),
                        items: items.clone(),
                    })
                    .collect(),
            ),
        }
    }

    /// The plan the slot state derives from this snapshot, read off a default
    /// state so the snapshot is never rejected as old.
    trait TapPlan {
        fn tap_plan(self) -> MenuBarSyncPlan;
    }

    impl TapPlan for NativeMenuBarSnapshot {
        fn tap_plan(self) -> MenuBarSyncPlan {
            MenuBarSlotState::default()
                .apply_snapshot(&self)
                .expect("a fresh state accepts any snapshot")
        }
    }

    fn filled(generation: u64) -> MenuSlotFill {
        MenuSlotFill::Filled(MenuBarGeneration::from_test_index(generation))
    }

    #[test]
    fn recompute_marks_all_slots_stale_and_one_deep_fill_fills_all() {
        let mut state = MenuBarSlotState::default();
        assert!(!state.needs_deep_fill());

        // Initial shallow publish marks every slot Stale.
        assert!(matches!(
            state.apply_snapshot(&shallow(
                1,
                10,
                &[("file", "File"), ("probe", "AlphaProbe")],
            )),
            Some(MenuBarSyncPlan::RebuildShallow { .. })
        ));
        assert!(state.needs_deep_fill());
        assert_eq!(state.slots[0].fill, MenuSlotFill::Stale);
        assert_eq!(state.slots[1].fill, MenuSlotFill::Stale);

        // One deep fill brings EVERY slot to Filled(2) with the answer's items.
        assert!(matches!(
            state.apply_snapshot(&deep(
                2,
                10,
                &[
                    ("file", "File", vec![action(1, "Open")]),
                    ("probe", "AlphaProbe", vec![action(2, "Alpha Item")]),
                ],
            )),
            Some(MenuBarSyncPlan::Deep { .. })
        ));
        assert!(!state.needs_deep_fill());
        assert_eq!(state.slots[0].fill, filled(2));
        assert_eq!(state.slots[1].fill, filled(2));

        // Recompute (buffer switch) marks ALL slots Stale again.
        assert!(
            state
                .apply_snapshot(&shallow(3, 10, &[("file", "File"), ("probe", "BetaProbe")]))
                .is_some()
        );
        assert!(state.needs_deep_fill());
        assert_eq!(state.slots[0].fill, MenuSlotFill::Stale);
        assert_eq!(state.slots[1].fill, MenuSlotFill::Stale);

        // One deep fill (e.g. opening File) refills both File and BetaProbe.
        assert!(
            state
                .apply_snapshot(&deep(
                    4,
                    10,
                    &[
                        ("file", "File", vec![action(1, "Open")]),
                        ("probe", "BetaProbe", vec![action(2, "Beta Item")]),
                    ],
                ))
                .is_some()
        );
        assert!(!state.needs_deep_fill());
        assert_eq!(state.slots[0].fill, filled(4));
        assert_eq!(state.slots[1].fill, filled(4));
    }

    /// B1 (review 983-r2): a deep answer is built from the newest recompute.
    /// When that recompute's own shallow snapshot is still queued on `cmd_rx`,
    /// the deep answer reaches the bar first and its pane list differs from the
    /// published slots. It must establish the slots under its own headings;
    /// the older shallow snapshot is rejected when it finally arrives.
    #[test]
    fn a_deep_answer_newer_than_the_published_slots_re_establishes_them() {
        let mut state = MenuBarSlotState::default();
        state.apply_snapshot(&shallow(
            1,
            10,
            &[("file", "File"), ("alpha", "AlphaProbe")],
        ));

        // Recompute 2 queued [file, beta]; deep fill 3 answered before it.
        let plan = state.apply_snapshot(&deep(
            3,
            10,
            &[
                ("file", "File", vec![action(1, "Open")]),
                ("beta", "BetaProbe", vec![action(2, "Beta Item")]),
            ],
        ));
        assert!(matches!(plan, Some(MenuBarSyncPlan::Deep { .. })));
        let keys: Vec<&str> = state.slots.iter().map(|slot| slot.key.as_str()).collect();
        let titles: Vec<&str> = state.slots.iter().map(|slot| slot.title.as_str()).collect();
        assert_eq!(keys, ["file", "beta"]);
        assert_eq!(titles, ["File", "BetaProbe"]);
        assert_eq!(state.slots[0].fill, filled(3));
        assert_eq!(state.slots[1].fill, filled(3));
        assert_eq!(state.slots[1].items[0].label, "Beta Item");

        // The queued shallow snapshot of generation 2 arrives last: rejected.
        assert!(
            state
                .apply_snapshot(&shallow(2, 10, &[("file", "File"), ("beta", "BetaProbe")]))
                .is_none()
        );
        let keys: Vec<&str> = state.slots.iter().map(|slot| slot.key.as_str()).collect();
        assert_eq!(keys, ["file", "beta"]);
        assert_eq!(state.slots[1].fill, filled(3));
        assert!(!state.needs_deep_fill());
    }

    /// GNU's deep pass retitles every slot by index (`nsmenu.m:374-404`), so a
    /// recompute that renamed a pane without re-keying it shows at the deep
    /// fill, not one recompute later.
    #[test]
    fn a_deep_answer_retitles_a_slot_whose_key_did_not_change() {
        let mut state = MenuBarSlotState::default();
        state.apply_snapshot(&shallow(1, 10, &[("file", "File"), ("edit", "Edit")]));
        state.apply_snapshot(&deep(
            2,
            10,
            &[
                ("file", "File", vec![action(1, "Open")]),
                ("edit", "Edit (read-only)", vec![action(2, "Copy")]),
            ],
        ));
        assert_eq!(state.slots[1].key, "edit");
        assert_eq!(state.slots[1].title, "Edit (read-only)");
    }

    #[test]
    fn a_deep_answer_with_no_panes_clears_the_bar_instead_of_filling_empty_slots() {
        let mut state = MenuBarSlotState::default();
        state.apply_snapshot(&shallow(1, 10, &[("file", "File"), ("edit", "Edit")]));
        state.apply_snapshot(&deep(2, 10, &[("file", "File", vec![action(1, "Open")])]));
        assert_eq!(
            state.apply_snapshot(&deep(3, 10, &[])),
            Some(MenuBarSyncPlan::Clear {
                generation: MenuBarGeneration::from_test_index(3),
                frame_id: FrameId(10),
            })
        );
        assert!(state.slots.is_empty());
        assert!(!state.needs_deep_fill());
        assert!(state.fallback_cached_for_title("File").is_none());
    }

    #[test]
    fn monotonic_generation_rejects_older_shallow_snapshot_after_newer_deep_fill() {
        let mut state = MenuBarSlotState::default();
        assert!(
            state
                .apply_snapshot(&shallow(9, 10, &[("file", "File"), ("edit", "Edit")]))
                .is_some()
        );
        assert!(
            state
                .apply_snapshot(&deep(
                    11,
                    10,
                    &[
                        ("file", "File", vec![action(1, "Open")]),
                        ("edit", "Edit", vec![action(2, "Copy")]),
                    ],
                ))
                .is_some()
        );

        // An older deferred shallow snapshot (gen 10) from `cmd_rx` arriving
        // after deep fill gen 11 must be rejected by construction (F2).
        assert!(
            state
                .apply_snapshot(&shallow(10, 10, &[("file", "File"), ("edit", "Edit")]))
                .is_none()
        );
        assert_eq!(state.generation, MenuBarGeneration::from_test_index(11));
        assert!(!state.needs_deep_fill());
        assert_eq!(state.slots[0].fill, filled(11));
        assert_eq!(state.slots[1].fill, filled(11));
        assert_eq!(state.slots[0].items[0].label, "Open");
        assert_eq!(state.slots[1].items[0].label, "Copy");
    }

    #[test]
    fn slot_key_change_evicts_previous_fallback_cache_entry() {
        let mut state = MenuBarSlotState::default();
        state.apply_snapshot(&deep(
            1,
            10,
            &[
                ("file", "File", vec![action(1, "Open")]),
                ("alpha", "AlphaProbe", vec![action(2, "Alpha Item")]),
            ],
        ));
        assert!(state.fallback_cached_for_title("AlphaProbe").is_some());

        // Switching to a mode with a different key at slot 1 evicts the old cache.
        state.apply_snapshot(&shallow(2, 10, &[("file", "File"), ("beta", "BetaProbe")]));
        assert!(state.fallback_cached_for_title("BetaProbe").is_none());
        assert!(state.fallback_cached_for_title("AlphaProbe").is_none());
        assert!(state.needs_deep_fill());
    }

    #[test]
    fn disable_or_frame_change_clears_slots_and_cache() {
        let mut state = MenuBarSlotState::default();
        state.apply_snapshot(&deep(1, 10, &[("file", "File", vec![action(1, "Open")])]));
        assert!(!state.needs_deep_fill());

        // Frame switch to frame 20 clears cache and marks new shallow slots Stale.
        state.apply_snapshot(&shallow(2, 20, &[("file", "File")]));
        assert!(state.fallback_cached_for_title("File").is_none());
        assert!(state.needs_deep_fill());

        // Disabling clears slots and stops deep-fill requests.
        state.apply_snapshot(&NativeMenuBarSnapshot {
            generation: MenuBarGeneration::from_test_index(3),
            frame_id: FrameId(20),
            enabled: false,
            update: NativeMenuBarUpdate::Shallow(Vec::new()),
        });
        assert!(state.slots.is_empty());
        assert!(!state.needs_deep_fill());
    }

    /// Correction 2 (DESIGN OK #24699): a throw out of the menu-bar hooks is
    /// an abort, not a timeout. The evaluator drops the reply sender, and the
    /// wait must see the disconnect at once and say so by type.
    #[test]
    fn a_dropped_reply_sender_ends_the_wait_as_aborted_before_the_backstop() {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let (_cmd_tx, cmd_rx) = crossbeam_channel::bounded(16);
        let backstop = Duration::from_secs(5);
        drop(reply_tx);

        let started = std::time::Instant::now();
        let reply = wait_for_deep_fill(
            &reply_rx,
            &cmd_rx,
            &mut |_| {},
            &mut VecDeque::new(),
            backstop,
        );
        assert_eq!(reply, DeepReply::Aborted);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "an abort must be observed at once, not at the {:?} backstop (took {:?})",
            backstop,
            started.elapsed()
        );
    }

    #[test]
    fn no_answer_and_no_disconnect_within_the_backstop_is_a_timeout() {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let (_cmd_tx, cmd_rx) = crossbeam_channel::bounded(16);
        let started = std::time::Instant::now();
        let reply = wait_for_deep_fill(
            &reply_rx,
            &cmd_rx,
            &mut |_| {},
            &mut VecDeque::new(),
            Duration::from_millis(150),
        );
        assert_eq!(reply, DeepReply::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(150));
        drop(reply_tx);
    }

    #[test]
    fn an_answer_ends_the_wait_with_the_snapshot() {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let (_cmd_tx, cmd_rx) = crossbeam_channel::bounded(16);
        let snapshot = deep(7, 10, &[("file", "File", vec![action(1, "Open")])]);
        reply_tx.send(snapshot.clone()).unwrap();
        let reply = wait_for_deep_fill(
            &reply_rx,
            &cmd_rx,
            &mut |_| {},
            &mut VecDeque::new(),
            Duration::from_secs(5),
        );
        assert_eq!(reply, DeepReply::Filled(snapshot));
    }

    /// B2 (review 983-r2) at the wait: the clipboard request is handed to the
    /// service callback and every other command waits, payload intact, in the
    /// order it arrived.
    #[test]
    fn during_the_wait_only_clipboard_is_serviced_and_other_commands_wait_in_order() {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let (cmd_tx, cmd_rx) = crossbeam_channel::bounded(16);
        let (ack, _ack_rx) = std::sync::mpsc::sync_channel(1);
        let (clip_reply, _clip_rx) = crossbeam_channel::bounded(1);
        cmd_tx
            .send(RenderCommand::Asset(AssetCommand::PublishImageCacheUsage {
                ack,
            }))
            .unwrap();
        cmd_tx
            .send(RenderCommand::Clipboard(ClipboardCommand::GetOwnership {
                selection: ClipboardSelection::Clipboard,
                expires_at: std::time::Instant::now() + Duration::from_secs(30),
                reply: clip_reply,
            }))
            .unwrap();
        cmd_tx
            .send(RenderCommand::Lifecycle(LifecycleCommand::ResumeTty))
            .unwrap();
        // The evaluator then throws out of a hook: the reply sender is dropped.
        drop(reply_tx);

        let mut serviced = Vec::new();
        let mut deferred = VecDeque::new();
        let reply = wait_for_deep_fill(
            &reply_rx,
            &cmd_rx,
            &mut |command| serviced.push(command),
            &mut deferred,
            Duration::from_secs(5),
        );
        assert_eq!(reply, DeepReply::Aborted);
        assert!(matches!(
            serviced.as_slice(),
            [ClipboardCommand::GetOwnership { .. }]
        ));
        assert_eq!(deferred.len(), 2);
        assert!(matches!(
            deferred.pop_front(),
            Some(RenderCommand::Asset(
                AssetCommand::PublishImageCacheUsage { .. }
            ))
        ));
        assert!(matches!(
            deferred.pop_front(),
            Some(RenderCommand::Lifecycle(LifecycleCommand::ResumeTty))
        ));
    }

    /// GH #983 N2: a recompute plan that arrives while a menu is open is held,
    /// the latest plan winning, and handed over when the outermost menu closes.
    #[test]
    fn an_open_menu_holds_recompute_plans_until_the_outermost_menu_closes() {
        let mut session = MenuTrackingSession::default();
        assert!(!session.is_open());
        session.menu_will_open(MenuIdentity::new(0x1000));
        assert!(session.is_open());
        let first = shallow(1, 10, &[("file", "File")]).tap_plan();
        let latest = shallow(2, 10, &[("file", "File"), ("edit", "Edit")]).tap_plan();
        assert!(first.is_recompute() && latest.is_recompute());
        session.hold(first);
        session.hold(latest.clone());
        // Inner menus open and close inside the outer one: the plan keeps waiting.
        session.menu_will_open(MenuIdentity::new(0x2000));
        session.menu_will_open(MenuIdentity::new(0x3000));
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x3000)),
            TrackingClose::InnerClosed
        );
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x2000)),
            TrackingClose::InnerClosed
        );
        assert!(session.is_open());
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::OuterClosed(Some(latest))
        );
        assert!(!session.is_open());
    }

    /// GH #983 N2: closing a menu closes the menus opened inside it, and a
    /// later session starts clean.
    #[test]
    fn closing_a_menu_closes_the_menus_opened_inside_it() {
        let mut session = MenuTrackingSession::default();
        session.menu_will_open(MenuIdentity::new(0x1000));
        session.menu_will_open(MenuIdentity::new(0x2000));
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::OuterClosed(None)
        );
        session.menu_will_open(MenuIdentity::new(0x2000));
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x2000)),
            TrackingClose::OuterClosed(None)
        );
    }

    /// GH #983 N2: a close without its open is a reported no-op. The nesting
    /// count is the list of open menus, so it cannot underflow.
    #[test]
    fn a_close_without_an_open_is_an_unbalanced_no_op() {
        let mut session = MenuTrackingSession::default();
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::Unbalanced
        );
        assert!(!session.is_open());
        session.menu_will_open(MenuIdentity::new(0x1000));
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::OuterClosed(None)
        );
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::Unbalanced
        );
        assert_eq!(session, MenuTrackingSession::default());
    }

    /// GH #983 N2: the slot state names the generation whose items a plan
    /// removed, exactly when it does: a deep fill puts a generation on display
    /// and the next recompute (or clear) reports it once.
    #[test]
    fn a_plan_reports_the_generation_whose_items_it_removed() {
        let mut state = MenuBarSlotState::default();
        let recompute = MenuBarSyncPlan::RebuildShallow {
            generation: MenuBarGeneration::from_test_index(1),
            frame_id: FrameId(10),
            headings: Vec::new(),
        };
        assert_eq!(state.note_plan_applied(&recompute), None);
        let filled = deep(2, 10, &[("file", "File", vec![action(1, "Open")])]).tap_plan();
        assert_eq!(state.note_plan_applied(&filled), None);
        assert_eq!(state.note_plan_applied(&filled), None);
        assert_eq!(
            state.note_plan_applied(&recompute),
            Some(MenuBarGeneration::from_test_index(2))
        );
        assert_eq!(
            state.note_plan_applied(&MenuBarSyncPlan::Clear {
                generation: MenuBarGeneration::from_test_index(3),
                frame_id: FrameId(10),
            }),
            None
        );
    }

    /// GH #983 R3-B1: a recompute held while a menu was open must not be
    /// applied after a deep fill landed in the same session. Applying it would
    /// empty every submenu while the slots still say Filled, and the next
    /// `menuNeedsUpdate:` would then return early. The slot state owns the
    /// generation comparison, so the stale plan is dropped.
    #[test]
    fn a_held_recompute_is_superseded_by_a_deep_fill_in_the_same_session() {
        let mut state = MenuBarSlotState::default();
        let mut session = MenuTrackingSession::default();
        session.menu_will_open(MenuIdentity::new(0x1000));

        // A recompute arrives while the menu is open: its plan is held.
        let held = state
            .apply_snapshot(&shallow(
                1,
                10,
                &[("file", "File"), ("alpha", "AlphaProbe")],
            ))
            .expect("the first shallow snapshot is accepted");
        assert!(held.is_recompute());
        session.hold(held.clone());

        // A nested submenu opens: a deep fill lands and is applied at once.
        // Its items are on display, and it owes no discard.
        let deep_plan = state
            .apply_snapshot(&deep(2, 10, &[("file", "File", vec![action(1, "Open")])]))
            .expect("a deep answer newer than the held recompute is accepted");
        assert_eq!(state.note_plan_applied(&deep_plan), None);
        assert!(state.slots.iter().all(|slot| slot.fill == filled(2)));

        // The outermost close hands the stale recompute over. The slot state
        // rejects it, so the displayed items survive and no refill is needed.
        assert_eq!(
            session.menu_did_close(MenuIdentity::new(0x1000)),
            TrackingClose::OuterClosed(Some(held.clone()))
        );
        assert!(
            !state.held_plan_is_current(&held),
            "a recompute older than the applied deep fill is superseded"
        );
        assert!(!state.needs_deep_fill());
        assert!(state.slots.iter().all(|slot| slot.fill == filled(2)));
    }

    /// B2 (review 983-r2): the `menuNeedsUpdate:` wait services clipboard
    /// requests only, because the evaluator blocks on their replies. Every
    /// other command is deferred with its payload intact; the wait invents no
    /// reply.
    #[test]
    fn modal_wait_services_only_clipboard_and_defers_every_other_command_intact() {
        let later = std::time::Instant::now() + std::time::Duration::from_secs(30);

        let (reply, _rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Clipboard(ClipboardCommand::ClearSelection {
                selection: ClipboardSelection::Clipboard,
                expires_at: later,
                reply,
            })
            .classify_while_held(),
            HeldCommandClass::Serviced(ClipboardCommand::ClearSelection { .. })
        ));
        let (reply, _rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Clipboard(ClipboardCommand::GetSelection {
                selection: ClipboardSelection::Primary,
                request: neomacs_display_protocol::SelectionRequest::Targets,
                expires_at: later,
                reply,
            })
            .classify_while_held(),
            HeldCommandClass::Serviced(ClipboardCommand::GetSelection { .. })
        ));
        let (reply, _rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Clipboard(ClipboardCommand::GetOwnership {
                selection: ClipboardSelection::Clipboard,
                expires_at: later,
                reply,
            })
            .classify_while_held(),
            HeldCommandClass::Serviced(ClipboardCommand::GetOwnership { .. })
        ));

        // Reply-bearing commands the evaluator may be blocked on are deferred,
        // not answered: their reply channel travels with them untouched.
        let (reply, _reply_rx) = crossbeam_channel::bounded(1);
        let twin = reply.clone();
        let deferred = match RenderCommand::Window(WindowCommand::NsRunFilePanel {
            request: NsFilePanelRequest {
                kind: NsFilePanelKind::OpenFile,
                prompt: None,
                directory: None,
                initial_name: None,
            },
            reply,
        })
        .classify_while_held()
        {
            HeldCommandClass::Deferred(command) => command,
            other => panic!("NsRunFilePanel must be deferred, got {other:?}"),
        };
        match deferred {
            RenderCommand::Window(WindowCommand::NsRunFilePanel { reply, .. }) => {
                // Still the same live channel: the render thread can answer it.
                assert!(reply.same_channel(&twin));
            }
            other => panic!("payload changed: {other:?}"),
        }

        let (reply, _rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::CaptureDisplayDebugState { reply })
                .classify_while_held(),
            HeldCommandClass::Deferred(RenderCommand::Asset(
                AssetCommand::CaptureDisplayDebugState { .. }
            ))
        ));
        let (reply, _rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Diagnostics {
                reply
            }))
            .classify_while_held(),
            HeldCommandClass::Deferred(RenderCommand::Asset(AssetCommand::Video(
                VideoSessionCommand::Diagnostics { .. }
            )))
        ));

        let (ack, _ack_rx) = std::sync::mpsc::sync_channel(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::PublishImageCacheUsage { ack })
                .classify_while_held(),
            HeldCommandClass::Deferred(RenderCommand::Asset(
                AssetCommand::PublishImageCacheUsage { .. }
            ))
        ));
        assert!(matches!(
            RenderCommand::Lifecycle(LifecycleCommand::Shutdown).classify_while_held(),
            HeldCommandClass::Deferred(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
        ));
        assert!(matches!(
            RenderCommand::Lifecycle(LifecycleCommand::RunMainThreadTask(
                neomacs_display_protocol::MainThreadTask::new(|_| {})
            ))
            .classify_while_held(),
            HeldCommandClass::MainThreadTask(_)
        ));
        assert!(matches!(
            RenderCommand::Lifecycle(LifecycleCommand::WakeMainThreadPump).classify_while_held(),
            HeldCommandClass::WakePump
        ));
        #[cfg(target_os = "macos")]
        {
            let (reply, _rx) = crossbeam_channel::bounded(1);
            assert!(matches!(
                RenderCommand::Window(WindowCommand::NsRunAppleScript {
                    source: "1 + 2".to_owned(),
                    reply,
                })
                .classify_while_held(),
                HeldCommandClass::NsRunAppleScript { .. }
            ));
            let (reply, _rx) = crossbeam_channel::bounded(1);
            assert!(matches!(
                RenderCommand::Window(WindowCommand::NsPerformService {
                    service: "Make Sticky".to_owned(),
                    text: None,
                    reply,
                })
                .classify_while_held(),
                HeldCommandClass::NsPerformService { .. }
            ));
        }
        assert!(matches!(
            RenderCommand::Config(crate::thread_comm::ConfigCommand::SetCornerRadius {
                radius: 8.0
            })
            .classify_while_held(),
            HeldCommandClass::Deferred(RenderCommand::Config(
                crate::thread_comm::ConfigCommand::SetCornerRadius { radius: 8.0 }
            ))
        ));
    }

    #[test]
    fn wait_for_deep_fill_executes_main_thread_task_and_keeps_deferred_commands_arriving_during_select()
     {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (reply_tx, reply_rx) = crossbeam_channel::bounded::<NativeMenuBarSnapshot>(1);
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<RenderCommand>();
        let task_ran = Arc::new(AtomicBool::new(false));
        let task_ran_worker = Arc::clone(&task_ran);

        let sender = std::thread::spawn(move || {
            // Give `wait_for_deep_fill` time to block inside `select!`.
            std::thread::sleep(Duration::from_millis(20));
            cmd_tx
                .send(RenderCommand::Config(
                    crate::thread_comm::ConfigCommand::SetCornerRadius { radius: 12.0 },
                ))
                .expect("send deferred command during select");
            std::thread::sleep(Duration::from_millis(10));
            cmd_tx
                .send(RenderCommand::Lifecycle(
                    LifecycleCommand::RunMainThreadTask(
                        neomacs_display_protocol::MainThreadTask::new(move |_| {
                            task_ran_worker.store(true, Ordering::Release);
                        }),
                    ),
                ))
                .expect("send main-thread task during select");
            std::thread::sleep(Duration::from_millis(10));
            reply_tx
                .send(deep(3, 1, &[("file", "File", Vec::new())]))
                .expect("send deep reply");
        });

        let mut deferred = VecDeque::new();
        let outcome = wait_for_deep_fill(
            &reply_rx,
            &cmd_rx,
            &mut |_| {},
            &mut deferred,
            Duration::from_secs(2),
        );
        sender.join().expect("sender thread");

        assert!(
            matches!(outcome, DeepReply::Filled(_)),
            "expected Filled reply, got {outcome:?}"
        );
        assert!(
            task_ran.load(Ordering::Acquire),
            "RunMainThreadTask arriving during select! must be executed, not dropped"
        );
        assert!(
            deferred.iter().any(|cmd| matches!(
                cmd,
                RenderCommand::Config(crate::thread_comm::ConfigCommand::SetCornerRadius {
                    radius
                }) if (*radius - 12.0).abs() < f32::EPSILON
            )),
            "deferred RenderCommand arriving during select! must be preserved, got: {deferred:?}"
        );
    }
}
