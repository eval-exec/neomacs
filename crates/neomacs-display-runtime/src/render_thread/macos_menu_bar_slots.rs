//! Typed per-slot fill state for the macOS native global `NSMenu` bar
//! (GNU `EmacsMenu.needsUpdate`, `src/nsmenu.m:374-404, 505-511, 595, 726`).
//!
//! Kept platform-independent so its state transitions are unit-tested on every
//! host, while `macos_menu_bar.rs` drives AppKit `[NSApp mainMenu]` from it.

use neomacs_display_protocol::menu::{
    MenuBarGeneration, NativeMenuBarHeading, NativeMenuBarItem, NativeMenuBarPane,
    NativeMenuBarSnapshot, NativeMenuBarUpdate,
};
use std::collections::HashMap;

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
    pub(super) frame_id: u64,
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
    Clear,
    /// Shallow recompute: reconcile top-level slot headings and clear every
    /// submenu (`removeAllItems`).
    RebuildShallow { headings: Vec<NativeMenuBarHeading> },
    /// Deep fill answering the active shallow generation on the same frame:
    /// populate existing slots in place by pane key without shifting or
    /// retitling top-level items (F1).
    FillExistingByKey {
        generation: MenuBarGeneration,
        frame_id: u64,
        slots: Vec<MenuSlot>,
    },
    /// Deep fill on a fresh/switched frame without an intervening shallow
    /// snapshot: reconcile top-level headings and populate every submenu.
    RebuildDeep {
        generation: MenuBarGeneration,
        frame_id: u64,
        slots: Vec<MenuSlot>,
    },
}

/// Pure typed state of the macOS global menu bar's slots.
#[derive(Default, Debug)]
pub(super) struct MenuBarSlotState {
    pub(super) generation: MenuBarGeneration,
    pub(super) frame_id: u64,
    pub(super) enabled: bool,
    pub(super) slots: Vec<MenuSlot>,
    cached_pane_items: HashMap<String, CachedPaneItems>,
}

impl MenuBarSlotState {
    /// Apply a shallow or deep [`NativeMenuBarSnapshot`].
    ///
    /// - Rejects any snapshot whose [`MenuBarGeneration`] is older than
    ///   `self.generation` by construction (F2), returning `None`.
    /// - `Shallow(headings)` establishes the ordered slot list, marks every
    ///   slot [`MenuSlotFill::Stale`], and evicts fallback cache entries for
    ///   changed frames, disabling, or re-keyed slots.
    /// - `Deep(panes)` fills existing slots **by pane key** when answering the
    ///   same frame's active shallow bar (F1), never shifting or dropping
    ///   neighbouring slots.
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
            return Some(MenuBarSyncPlan::Clear);
        }

        match &snapshot.update {
            NativeMenuBarUpdate::Shallow(headings) => {
                if headings.is_empty() {
                    self.slots.clear();
                    return Some(MenuBarSyncPlan::Clear);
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
                    headings: headings.clone(),
                })
            }
            NativeMenuBarUpdate::Deep(panes) => {
                if same_frame && !self.slots.is_empty() {
                    // Structural F1 invariant: fill existing slots BY PANE KEY
                    // without ever removing, adding, or shifting slots.
                    let mut by_key: HashMap<&str, &NativeMenuBarPane> =
                        panes.iter().map(|pane| (pane.key.as_str(), pane)).collect();
                    for slot in &mut self.slots {
                        let items = by_key
                            .remove(slot.key.as_str())
                            .map(|pane| pane.items.clone())
                            .unwrap_or_default();
                        self.cached_pane_items.insert(
                            slot.key.clone(),
                            CachedPaneItems {
                                generation: snapshot.generation,
                                frame_id: snapshot.frame_id,
                                pane_key: slot.key.clone(),
                                items: items.clone(),
                            },
                        );
                        slot.items = items;
                        slot.fill = MenuSlotFill::Filled(snapshot.generation);
                    }
                    return Some(MenuBarSyncPlan::FillExistingByKey {
                        generation: snapshot.generation,
                        frame_id: snapshot.frame_id,
                        slots: self.slots.clone(),
                    });
                }

                if panes.is_empty() {
                    self.slots.clear();
                    return Some(MenuBarSyncPlan::Clear);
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
                Some(MenuBarSyncPlan::RebuildDeep {
                    generation: snapshot.generation,
                    frame_id: snapshot.frame_id,
                    slots: self.slots.clone(),
                })
            }
        }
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
            return Some(MenuBarSyncPlan::Clear);
        }
        if self
            .slots
            .iter()
            .any(|slot| matches!(slot.fill, MenuSlotFill::Stale))
        {
            Some(MenuBarSyncPlan::RebuildShallow {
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
            Some(MenuBarSyncPlan::RebuildDeep {
                generation: self.generation,
                frame_id: self.frame_id,
                slots: self.slots.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_comm::{
        AssetCommand, ClipboardCommand, ClipboardSelection, LifecycleCommand, ModalWaitCommand,
        RenderCommand, ReplyBearingCommand, VideoSessionCommand, WindowCommand,
    };
    use neomacs_display_protocol::menu::{MenuCheckState, NativeMenuBarItemKind};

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
            generation: MenuBarGeneration::new(generation),
            frame_id,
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
            generation: MenuBarGeneration::new(generation),
            frame_id,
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

        // One deep fill brings EVERY slot to Filled(2) in place by key.
        assert!(matches!(
            state.apply_snapshot(&deep(
                2,
                10,
                &[
                    ("file", "File", vec![action(1, "Open")]),
                    ("probe", "AlphaProbe", vec![action(2, "Alpha Item")]),
                ],
            )),
            Some(MenuBarSyncPlan::FillExistingByKey { .. })
        ));
        assert!(!state.needs_deep_fill());
        assert_eq!(
            state.slots[0].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(2))
        );
        assert_eq!(
            state.slots[1].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(2))
        );

        // Recompute (e.g. buffer switch with identical headings or retitled slot)
        // marks ALL slots Stale again.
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
        assert_eq!(
            state.slots[0].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(4))
        );
        assert_eq!(
            state.slots[1].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(4))
        );
    }

    #[test]
    fn deep_fill_fills_existing_slots_by_pane_key_and_never_shifts_empty_or_missing_panes() {
        let mut state = MenuBarSlotState::default();
        assert!(
            state
                .apply_snapshot(&shallow(
                    1,
                    10,
                    &[("empty", "EmptyPane"), ("file", "File"), ("edit", "Edit")],
                ))
                .is_some()
        );

        // Even if a deep payload omits `empty` or sends panes out of order,
        // filling by pane key preserves every slot's index, title, and items (F1).
        let plan = state.apply_snapshot(&deep(
            2,
            10,
            &[
                ("edit", "Edit", vec![action(2, "Copy")]),
                ("file", "File", vec![action(1, "Open")]),
            ],
        ));
        assert!(matches!(
            plan,
            Some(MenuBarSyncPlan::FillExistingByKey { .. })
        ));
        assert_eq!(state.slots.len(), 3);
        assert_eq!(state.slots[0].key, "empty");
        assert_eq!(state.slots[0].title, "EmptyPane");
        assert!(state.slots[0].items.is_empty());
        assert_eq!(state.slots[1].key, "file");
        assert_eq!(state.slots[1].title, "File");
        assert_eq!(state.slots[1].items[0].label, "Open");
        assert_eq!(state.slots[2].key, "edit");
        assert_eq!(state.slots[2].title, "Edit");
        assert_eq!(state.slots[2].items[0].label, "Copy");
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
        assert_eq!(state.generation, MenuBarGeneration::new(11));
        assert!(!state.needs_deep_fill());
        assert_eq!(
            state.slots[0].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(11))
        );
        assert_eq!(
            state.slots[1].fill,
            MenuSlotFill::Filled(MenuBarGeneration::new(11))
        );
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
            generation: MenuBarGeneration::new(3),
            frame_id: 20,
            enabled: false,
            update: NativeMenuBarUpdate::Shallow(Vec::new()),
        });
        assert!(state.slots.is_empty());
        assert!(!state.needs_deep_fill());
    }

    #[test]
    fn modal_wait_classifies_all_reply_bearing_commands_and_defers_fire_and_forget() {
        let (clip_tx, _clip_rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Clipboard(ClipboardCommand::GetOwnership {
                selection: ClipboardSelection::Clipboard,
                expires_at: std::time::Instant::now(),
                reply: clip_tx,
            })
            .classify_for_modal_wait(),
            ModalWaitCommand::ReplyBearing(ReplyBearingCommand::Clipboard(_))
        ));

        let (file_tx, _file_rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Window(WindowCommand::NsRunFilePanel {
                request: neomacs_display_protocol::NsFilePanelRequest {
                    kind: neomacs_display_protocol::NsFilePanelKind::OpenFile,
                    prompt: None,
                    directory: None,
                    initial_name: None,
                },
                reply: file_tx,
            })
            .classify_for_modal_wait(),
            ModalWaitCommand::ReplyBearing(ReplyBearingCommand::NsRunFilePanel { .. })
        ));

        let (ack_tx, _ack_rx) = std::sync::mpsc::sync_channel(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::PublishImageCacheUsage { ack: ack_tx })
                .classify_for_modal_wait(),
            ModalWaitCommand::ReplyBearing(ReplyBearingCommand::PublishImageCacheUsage { .. })
        ));

        let (dbg_tx, _dbg_rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::CaptureDisplayDebugState { reply: dbg_tx })
                .classify_for_modal_wait(),
            ModalWaitCommand::ReplyBearing(ReplyBearingCommand::CaptureDisplayDebugState { .. })
        ));

        let (vid_tx, _vid_rx) = crossbeam_channel::bounded(1);
        assert!(matches!(
            RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Diagnostics {
                reply: vid_tx,
            }))
            .classify_for_modal_wait(),
            ModalWaitCommand::ReplyBearing(ReplyBearingCommand::VideoDiagnostics { .. })
        ));

        assert!(matches!(
            RenderCommand::Lifecycle(LifecycleCommand::Shutdown).classify_for_modal_wait(),
            ModalWaitCommand::FireAndForget(_)
        ));
    }
}
