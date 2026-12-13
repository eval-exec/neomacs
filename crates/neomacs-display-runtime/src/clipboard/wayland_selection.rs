//! Coalescing finite state machine for Wayland CLIPBOARD and PRIMARY ownership.
//!
//! Wayland selections (`wl_data_device` / `zwp_primary_selection_device_v1`)
//! are pull-based: `set_selection` announces MIME types and ownership, while
//! payload bytes are only read when another client invokes `receive`.
//!
//! Unconditionally creating a new `wl_data_source` + `set_selection` +
//! `wl_display.sync` on every `ClipboardCommand::SetText` during a burst (such
//! as executing a keyboard macro 1,000+ times with kills or
//! `select-active-regions`) floods the compositor, XWayland, and clipboard
//! managers (e.g. Klipper) with thousands of selection handoffs per second.
//!
//! This state machine enforces two invariants simultaneously:
//! 1. **Immediate consistency:** Every store updates the live shared payload
//!    in memory immediately, so both local Emacs reads (`gui-get-selection`,
//!    matching GNU `LOCAL_SELECTION`, `pgtkselect.c:176-200`) and pull-based
//!    pastes from other Wayland clients observe the newest text immediately.
//! 2. **Bounded protocol announcements:** Initial acquisition, foreign
//!    takeover recovery, disown, and ordinary interactive updates (separated by
//!    at least [`REANNOUNCE_COALESCE_WINDOW`]) announce immediately; identical
//!    repeats are no-ops; rapid bursts swap the live payload in place (zero
//!    protocol traffic) and arm one trailing-edge re-announcement once the
//!    burst settles so clipboard managers and XWayland receive the final value.

use crate::thread_comm::ClipboardSelection;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Minimum interval between consecutive compositor `set_selection`
/// announcements when this process already owns the same selection token.
pub(crate) const REANNOUNCE_COALESCE_WINDOW: Duration = Duration::from_millis(50);

/// Shared live UTF-8 payload read by an active Wayland `DataTransferSend`
/// callback.
#[derive(Clone, Debug)]
pub(crate) struct LiveSelectionPayload {
    bytes: Arc<RwLock<Arc<[u8]>>>,
}

impl LiveSelectionPayload {
    pub(crate) fn new(text: &str) -> Self {
        Self {
            bytes: Arc::new(RwLock::new(Arc::from(text.as_bytes()))),
        }
    }

    /// Atomically replace the served bytes for any subsequent external paste.
    pub(crate) fn replace(&self, text: &str) {
        let next: Arc<[u8]> = Arc::from(text.as_bytes());
        let mut guard = self
            .bytes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next;
    }

    /// O(1) snapshot of the currently served UTF-8 bytes.
    pub(crate) fn snapshot(&self) -> Arc<[u8]> {
        let guard = self
            .bytes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(&guard)
    }
}

/// Platform-independent view of Winit's `SelectionOwnership` so the state
/// machine can be exhaustively unit-tested without a live Wayland event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveOwnership<T> {
    Owned(T),
    NotOwned,
    Unobservable,
}

/// Action the caller must take on Winit's Wayland event loop for one store.
#[derive(Debug)]
pub(crate) enum StorePlan {
    /// Already own the matching source with identical text; zero protocol work.
    Unchanged,
    /// Already own the matching source within a burst; the live payload was
    /// updated in place and a trailing re-announcement was scheduled.
    CoalescedInPlace,
    /// Call `event_loop.set_selection(kind, send_data)` backed by `payload`,
    /// then call [`WaylandSelectionState::commit_announced`] on `Ok(token)`.
    AnnounceNow { payload: LiveSelectionPayload },
}

/// Action the caller must take when servicing trailing-edge flush deadlines.
#[derive(Debug)]
pub(crate) enum FlushPlan {
    None,
    /// Call `event_loop.set_selection(kind, send_data)` backed by `payload`,
    /// then call [`WaylandSelectionState::commit_announced`] on `Ok(token)` or
    /// [`WaylandSelectionState::settle_unfocused_flush`] on `Err(NoFocus)`.
    Announce {
        text: String,
        payload: LiveSelectionPayload,
    },
}

#[derive(Debug, Default)]
enum SelectionSlot<T> {
    #[default]
    Unowned,
    Clean {
        token: T,
        text: String,
        payload: LiveSelectionPayload,
        last_announced_at: Instant,
    },
    Dirty {
        token: T,
        text: String,
        payload: LiveSelectionPayload,
        flush_at: Instant,
    },
}

impl<T: Copy + Eq> SelectionSlot<T> {
    fn prepare_store(
        &mut self,
        text: &str,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> StorePlan {
        let LiveOwnership::Owned(live_token) = ownership else {
            // Foreign client took over, no owner, or unfocused: cannot rely on
            // an in-place swap; try a fresh `set_selection` (which cleanly
            // yields `NoFocus` if unfocused).
            if matches!(ownership, LiveOwnership::NotOwned) {
                *self = Self::Unowned;
            }
            return StorePlan::AnnounceNow {
                payload: LiveSelectionPayload::new(text),
            };
        };

        match self {
            Self::Clean {
                token,
                text: current_text,
                payload,
                last_announced_at,
            } if *token == live_token => {
                if current_text == text {
                    return StorePlan::Unchanged;
                }
                if now.saturating_duration_since(*last_announced_at) >= REANNOUNCE_COALESCE_WINDOW {
                    // Normal interactive copy outside a burst: announce
                    // immediately so clipboard managers and XWayland see the
                    // change with zero added latency.
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(text),
                    };
                }
                // Burst update: swap the live payload immediately and coalesce
                // protocol re-announcement onto one trailing flush.
                payload.replace(text);
                let payload = payload.clone();
                let token = *token;
                *self = Self::Dirty {
                    token,
                    text: text.to_owned(),
                    payload,
                    flush_at: now + REANNOUNCE_COALESCE_WINDOW,
                };
                StorePlan::CoalescedInPlace
            }
            Self::Dirty {
                token,
                text: current_text,
                payload,
                flush_at,
            } if *token == live_token => {
                if current_text != text {
                    payload.replace(text);
                    current_text.clear();
                    current_text.push_str(text);
                }
                *flush_at = now + REANNOUNCE_COALESCE_WINDOW;
                StorePlan::CoalescedInPlace
            }
            // Either `Unowned`, or Winit reported a different live token (e.g.
            // adopted an earlier source or switched seat): announce a fresh
            // source so our token and payload stay synchronized.
            _ => StorePlan::AnnounceNow {
                payload: LiveSelectionPayload::new(text),
            },
        }
    }

    fn commit_announced(
        &mut self,
        token: T,
        text: String,
        payload: LiveSelectionPayload,
        now: Instant,
    ) {
        *self = Self::Clean {
            token,
            text,
            payload,
            last_announced_at: now,
        };
    }

    fn clear(&mut self) {
        *self = Self::Unowned;
    }

    fn local_text(&mut self, ownership: LiveOwnership<T>) -> Option<&str> {
        match ownership {
            LiveOwnership::Owned(_) => match self {
                Self::Clean { text, .. } | Self::Dirty { text, .. } => Some(text.as_str()),
                Self::Unowned => None,
            },
            LiveOwnership::NotOwned => {
                *self = Self::Unowned;
                None
            }
            LiveOwnership::Unobservable => None,
        }
    }

    fn flush_deadline(&self) -> Option<Instant> {
        match self {
            Self::Dirty { flush_at, .. } => Some(*flush_at),
            Self::Unowned | Self::Clean { .. } => None,
        }
    }

    fn prepare_flush(&mut self, ownership: LiveOwnership<T>, now: Instant) -> FlushPlan {
        let Self::Dirty {
            token,
            text,
            payload,
            flush_at,
        } = self
        else {
            return FlushPlan::None;
        };
        if now < *flush_at {
            return FlushPlan::None;
        }
        match ownership {
            LiveOwnership::Owned(live_token) if live_token == *token => {
                let text = text.clone();
                let payload = LiveSelectionPayload::new(&text);
                FlushPlan::Announce { text, payload }
            }
            LiveOwnership::Unobservable => {
                // Focus left before the trailing flush fired. The live payload
                // already serves `text` to pasting clients while unfocused;
                // move to `Clean` so `about_to_wait` does not spin waiting for
                // focus to return.
                let token = *token;
                let text = std::mem::take(text);
                let payload = payload.clone();
                *self = Self::Clean {
                    token,
                    text,
                    payload,
                    last_announced_at: now,
                };
                FlushPlan::None
            }
            LiveOwnership::Owned(_) | LiveOwnership::NotOwned => {
                // Ownership changed or a foreign client took over before the
                // trailing flush fired; never steal the selection back.
                *self = Self::Unowned;
                FlushPlan::None
            }
        }
    }

    fn settle_unfocused_flush(&mut self, now: Instant) {
        if let Self::Dirty {
            token,
            text,
            payload,
            ..
        } = self
        {
            let token = *token;
            let text = std::mem::take(text);
            let payload = payload.clone();
            *self = Self::Clean {
                token,
                text,
                payload,
                last_announced_at: now,
            };
        }
    }
}

/// Per-selection Wayland ownership and burst-coalescing state for CLIPBOARD
/// and PRIMARY.
#[derive(Debug)]
pub(crate) struct WaylandSelectionState<T> {
    clipboard: SelectionSlot<T>,
    primary: SelectionSlot<T>,
}

impl<T> Default for WaylandSelectionState<T> {
    fn default() -> Self {
        Self {
            clipboard: SelectionSlot::Unowned,
            primary: SelectionSlot::Unowned,
        }
    }
}

impl<T: Copy + Eq> WaylandSelectionState<T> {
    fn slot(&self, selection: ClipboardSelection) -> &SelectionSlot<T> {
        match selection {
            ClipboardSelection::Clipboard => &self.clipboard,
            ClipboardSelection::Primary => &self.primary,
        }
    }

    fn slot_mut(&mut self, selection: ClipboardSelection) -> &mut SelectionSlot<T> {
        match selection {
            ClipboardSelection::Clipboard => &mut self.clipboard,
            ClipboardSelection::Primary => &mut self.primary,
        }
    }

    pub(crate) fn prepare_store(
        &mut self,
        selection: ClipboardSelection,
        text: &str,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> StorePlan {
        self.slot_mut(selection).prepare_store(text, ownership, now)
    }

    pub(crate) fn commit_announced(
        &mut self,
        selection: ClipboardSelection,
        token: T,
        text: String,
        payload: LiveSelectionPayload,
        now: Instant,
    ) {
        self.slot_mut(selection)
            .commit_announced(token, text, payload, now);
    }

    pub(crate) fn clear(&mut self, selection: ClipboardSelection) {
        self.slot_mut(selection).clear();
    }

    pub(crate) fn local_text(
        &mut self,
        selection: ClipboardSelection,
        ownership: LiveOwnership<T>,
    ) -> Option<&str> {
        self.slot_mut(selection).local_text(ownership)
    }

    pub(crate) fn next_flush_deadline(&self) -> Option<Instant> {
        match (
            self.slot(ClipboardSelection::Clipboard).flush_deadline(),
            self.slot(ClipboardSelection::Primary).flush_deadline(),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(crate) fn prepare_flush(
        &mut self,
        selection: ClipboardSelection,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> FlushPlan {
        self.slot_mut(selection).prepare_flush(ownership, now)
    }

    pub(crate) fn settle_unfocused_flush(&mut self, selection: ClipboardSelection, now: Instant) {
        self.slot_mut(selection).settle_unfocused_flush(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_repeat_while_owned_is_zero_traffic_noop() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let payload = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "same line",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected initial AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            ClipboardSelection::Clipboard,
            1,
            "same line".to_owned(),
            payload,
            t0,
        );

        for i in 1..=1_500 {
            let now = t0 + Duration::from_millis(i);
            assert!(matches!(
                state.prepare_store(
                    ClipboardSelection::Clipboard,
                    "same line",
                    LiveOwnership::Owned(1),
                    now,
                ),
                StorePlan::Unchanged
            ));
        }
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            state.local_text(ClipboardSelection::Clipboard, LiveOwnership::Owned(1)),
            Some("same line")
        );
    }

    #[test]
    fn rapid_distinct_burst_coalesces_into_one_initial_and_one_trailing_announce() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let live_payload = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "line 0",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected initial AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            ClipboardSelection::Clipboard,
            10,
            "line 0".to_owned(),
            live_payload.clone(),
            t0,
        );

        let mut announces = 1usize;
        for i in 1..1_500u64 {
            let now = t0 + Duration::from_millis(i * 2);
            let text = format!("line {i}");
            match state.prepare_store(
                ClipboardSelection::Clipboard,
                &text,
                LiveOwnership::Owned(10),
                now,
            ) {
                StorePlan::CoalescedInPlace => {}
                StorePlan::AnnounceNow { .. } => announces += 1,
                StorePlan::Unchanged => panic!("distinct text must not be Unchanged"),
            }
            // Pull-based Wayland paste sees the latest text immediately.
            assert_eq!(live_payload.snapshot().as_ref(), text.as_bytes());
        }
        assert_eq!(announces, 1, "entire burst must produce 0 extra announces");
        assert_eq!(
            state.local_text(ClipboardSelection::Clipboard, LiveOwnership::Owned(10)),
            Some("line 1499")
        );

        let deadline = state
            .next_flush_deadline()
            .expect("dirty burst must arm trailing flush");
        assert!(matches!(
            state.prepare_flush(
                ClipboardSelection::Clipboard,
                LiveOwnership::Owned(10),
                deadline - Duration::from_millis(1),
            ),
            FlushPlan::None
        ));

        let (flushed_text, flushed_payload) = match state.prepare_flush(
            ClipboardSelection::Clipboard,
            LiveOwnership::Owned(10),
            deadline,
        ) {
            FlushPlan::Announce { text, payload } => (text, payload),
            other => panic!("expected trailing FlushPlan::Announce, got {other:?}"),
        };
        assert_eq!(flushed_text, "line 1499");
        assert_eq!(flushed_payload.snapshot().as_ref(), b"line 1499");

        state.commit_announced(
            ClipboardSelection::Clipboard,
            11,
            flushed_text,
            flushed_payload,
            deadline,
        );
        assert_eq!(state.next_flush_deadline(), None);
    }

    #[test]
    fn spaced_interactive_copies_announce_immediately_without_coalescing_delay() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "first",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(ClipboardSelection::Clipboard, 1, "first".to_owned(), p1, t0);

        let t1 = t0 + REANNOUNCE_COALESCE_WINDOW;
        let p2 = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "second",
            LiveOwnership::Owned(1),
            t1,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected immediate AnnounceNow after window, got {other:?}"),
        };
        assert_eq!(p2.snapshot().as_ref(), b"second");
        state.commit_announced(
            ClipboardSelection::Clipboard,
            2,
            "second".to_owned(),
            p2,
            t1,
        );
        assert_eq!(state.next_flush_deadline(), None);
    }

    #[test]
    fn foreign_takeover_cancels_pending_flush_and_never_steals_selection() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "a",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(ClipboardSelection::Clipboard, 1, "a".to_owned(), p1, t0);

        assert!(matches!(
            state.prepare_store(
                ClipboardSelection::Clipboard,
                "b",
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(5),
            ),
            StorePlan::CoalescedInPlace
        ));
        let deadline = state.next_flush_deadline().expect("dirty deadline");

        // Another client took CLIPBOARD before the trailing flush fired.
        assert!(matches!(
            state.prepare_flush(
                ClipboardSelection::Clipboard,
                LiveOwnership::NotOwned,
                deadline,
            ),
            FlushPlan::None
        ));
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            state.local_text(ClipboardSelection::Clipboard, LiveOwnership::NotOwned),
            None
        );
    }

    #[test]
    fn unfocused_trailing_flush_clears_deadline_without_losing_live_payload() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            ClipboardSelection::Primary,
            "sel1",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(
            ClipboardSelection::Primary,
            7,
            "sel1".to_owned(),
            p1.clone(),
            t0,
        );

        assert!(matches!(
            state.prepare_store(
                ClipboardSelection::Primary,
                "sel2",
                LiveOwnership::Owned(7),
                t0 + Duration::from_millis(2),
            ),
            StorePlan::CoalescedInPlace
        ));
        let deadline = state.next_flush_deadline().expect("dirty deadline");

        // User Alt-Tabbed away before trailing flush: payload already serves
        // "sel2", and deadline clears so the event loop stays idle.
        assert!(matches!(
            state.prepare_flush(
                ClipboardSelection::Primary,
                LiveOwnership::Unobservable,
                deadline,
            ),
            FlushPlan::None
        ));
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(p1.snapshot().as_ref(), b"sel2");
        // When focus returns and Winit still reports Owned(7), local text is intact.
        assert_eq!(
            state.local_text(ClipboardSelection::Primary, LiveOwnership::Owned(7)),
            Some("sel2")
        );
    }

    #[test]
    fn disown_cancels_pending_flush_and_clears_local_text() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            ClipboardSelection::Clipboard,
            "a",
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(ClipboardSelection::Clipboard, 1, "a".to_owned(), p1, t0);
        let _ = state.prepare_store(
            ClipboardSelection::Clipboard,
            "b",
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(2),
        );
        assert!(state.next_flush_deadline().is_some());

        state.clear(ClipboardSelection::Clipboard);
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            state.local_text(ClipboardSelection::Clipboard, LiveOwnership::Owned(1)),
            None
        );
    }

    #[test]
    fn clipboard_and_primary_slots_are_independent_and_report_earliest_deadline() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        for (sel, tok) in [
            (ClipboardSelection::Clipboard, 1u64),
            (ClipboardSelection::Primary, 2u64),
        ] {
            let p = match state.prepare_store(sel, "init", LiveOwnership::NotOwned, t0) {
                StorePlan::AnnounceNow { payload } => payload,
                _ => unreachable!(),
            };
            state.commit_announced(sel, tok, "init".to_owned(), p, t0);
        }

        let _ = state.prepare_store(
            ClipboardSelection::Primary,
            "p-burst",
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(10),
        );
        let _ = state.prepare_store(
            ClipboardSelection::Clipboard,
            "c-burst",
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(25),
        );

        assert_eq!(
            state.next_flush_deadline(),
            Some(t0 + Duration::from_millis(10) + REANNOUNCE_COALESCE_WINDOW)
        );
    }
}
