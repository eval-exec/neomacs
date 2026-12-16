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

use neomacs_display_protocol::{SelectionError, SelectionOfferData};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Minimum interval between consecutive compositor `set_selection`
/// announcements when this process already owns the same selection token.
pub(crate) const REANNOUNCE_COALESCE_WINDOW: Duration = Duration::from_millis(50);

/// The two selection slots Wayland implements natively.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WaylandSlot {
    Clipboard,
    Primary,
}

impl WaylandSlot {
    pub(crate) fn from_selection(
        selection: &neomacs_display_protocol::SelectionName,
    ) -> Result<Self, SelectionError> {
        if selection.is_clipboard() {
            Ok(Self::Clipboard)
        } else if selection.is_primary() {
            Ok(Self::Primary)
        } else {
            Err(SelectionError::Unsupported(
                neomacs_display_protocol::SelectionCapability::NamedSelections,
            ))
        }
    }
}

/// Shared live multi-target offer read by an active Wayland
/// `DataTransferSend` callback.
#[derive(Clone, Debug)]
pub(crate) struct LiveSelectionPayload {
    offer: Arc<RwLock<Arc<SelectionOfferData>>>,
    /// Offers from replaced sources whose target sets differ from the live
    /// one. The compositor may reject a same-serial replacement and keep the
    /// previous source; its data requests still dispatch through this payload
    /// and must find the entries that source advertised.
    retained: Arc<RwLock<Vec<Arc<SelectionOfferData>>>>,
}

impl LiveSelectionPayload {
    pub(crate) fn new(offer: Arc<SelectionOfferData>) -> Self {
        Self {
            offer: Arc::new(RwLock::new(offer)),
            retained: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub(crate) fn new_with_retained(
        offer: Arc<SelectionOfferData>,
        retained: Vec<Arc<SelectionOfferData>>,
    ) -> Self {
        Self {
            offer: Arc::new(RwLock::new(offer)),
            retained: Arc::new(RwLock::new(retained)),
        }
    }

    pub(crate) fn retained(&self) -> Vec<Arc<SelectionOfferData>> {
        self.retained
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Atomically replace the served offer for any subsequent external paste.
    pub(crate) fn replace(&self, offer: Arc<SelectionOfferData>) {
        let mut guard = self
            .offer
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = offer;
    }

    /// O(1) snapshot of the currently served offer.
    pub(crate) fn snapshot(&self) -> Arc<SelectionOfferData> {
        let guard = self
            .offer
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
    /// No client owns the selection.
    NotOwned,
    /// Another client owns the selection.
    Foreign,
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
    /// A previous store is waiting for seat focus; its pending offer was
    /// replaced in place and will be announced when a focus serial arrives.
    Deferred,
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
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
    },
}

#[derive(Debug, Default)]
enum SelectionSlot<T> {
    #[default]
    Unowned,
    /// The user stored an offer while Wayland had no focused seat serial yet.
    /// No compositor source exists, but local reads serve the latest offer and
    /// a focused-seat retry announces it once a serial arrives.
    Pending {
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
    },
    Clean {
        token: T,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        last_announced_at: Instant,
    },
    Dirty {
        token: T,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        flush_at: Instant,
    },
}

pub(crate) fn target_type_hint(target: &str) -> Option<winit::data_transfer::TypeHint> {
    use winit::data_transfer::TypeHint;

    match target {
        "STRING"
        | "UTF8_STRING"
        | "TEXT"
        | "COMPOUND_TEXT"
        | "C_STRING"
        | "text/plain"
        | "text/plain;charset=utf-8" => Some(TypeHint::Plaintext),
        "text/html" | "text/html;charset=utf-8" => Some(TypeHint::Html),
        "text/uri-list" => Some(TypeHint::UriList),
        "application/rtf" => Some(TypeHint::Rtf),
        "image/png" => Some(TypeHint::Image {
            extension_hint: Some("png"),
        }),
        "image/jpeg" | "image/pjpeg" => Some(TypeHint::Image {
            extension_hint: Some("jpg"),
        }),
        "image/gif" => Some(TypeHint::Image {
            extension_hint: Some("gif"),
        }),
        "image/bmp" => Some(TypeHint::Image {
            extension_hint: Some("bmp"),
        }),
        "image/webp" => Some(TypeHint::Image {
            extension_hint: Some("webp"),
        }),
        "image/tiff" => Some(TypeHint::Image {
            extension_hint: Some("tiff"),
        }),
        "image/svg+xml" => Some(TypeHint::Image {
            extension_hint: Some("svg"),
        }),
        "image/x-icon" => Some(TypeHint::Image {
            extension_hint: Some("ico"),
        }),
        "audio/wav" | "audio/wave" | "audio/x-wav" | "audio/vnd.wav" | "audio/vnd.wave" => {
            Some(TypeHint::Audio {
                extension_hint: Some("wav"),
            })
        }
        "audio/mpeg" => Some(TypeHint::Audio {
            extension_hint: Some("mp3"),
        }),
        "audio/ogg" => Some(TypeHint::Audio {
            extension_hint: Some("ogg"),
        }),
        "audio/flac" => Some(TypeHint::Audio {
            extension_hint: Some("flac"),
        }),
        "audio/aac" => Some(TypeHint::Audio {
            extension_hint: Some("aac"),
        }),
        _ => None,
    }
}

fn plaintext_utf8_servable(offer: &SelectionOfferData) -> bool {
    if offer.decoded_text().is_some() {
        return true;
    }
    offer.entries().iter().any(|entry| {
        matches!(
            entry.data(),
            neomacs_display_protocol::SelectionData::Bytes(_)
        ) && entry
            .effective_wire_type()
            .is_ok_and(|wire| matches!(wire.as_str(), "UTF8_STRING" | "text/plain;charset=utf-8"))
    })
}

pub(crate) fn native_registration_hints(
    offer: &SelectionOfferData,
) -> Vec<winit::data_transfer::TypeHint> {
    let mut hints = Vec::new();
    for entry in offer.entries() {
        if !matches!(
            entry.data(),
            neomacs_display_protocol::SelectionData::Bytes(_)
        ) {
            continue;
        }
        if let Some(hint) = target_type_hint(entry.advertised().as_str()) {
            if hint == winit::data_transfer::TypeHint::Plaintext && !plaintext_utf8_servable(offer)
            {
                continue;
            }
            if !hints.contains(&hint) {
                hints.push(hint);
            }
        }
    }
    hints
}

fn same_native_registration(left: &SelectionOfferData, right: &SelectionOfferData) -> bool {
    let left = native_registration_hints(left);
    let right = native_registration_hints(right);
    left.len() == right.len() && left.iter().all(|hint| right.contains(hint))
}

fn replacement_payload(
    offer: Arc<SelectionOfferData>,
    previous_offer: &Arc<SelectionOfferData>,
    previous_payload: &LiveSelectionPayload,
) -> LiveSelectionPayload {
    let mut retained = previous_payload.retained();
    retained.retain(|entry| {
        !same_native_registration(entry, previous_offer) && !same_native_registration(entry, &offer)
    });
    retained.push(Arc::clone(previous_offer));
    LiveSelectionPayload::new_with_retained(offer, retained)
}

impl<T: Copy + Eq> SelectionSlot<T> {
    fn prepare_store(
        &mut self,
        offer: Arc<SelectionOfferData>,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> StorePlan {
        let LiveOwnership::Owned(live_token) = ownership else {
            // While unfocused/unobservable, a pending store cannot be
            // announced yet; replace its offer so local reads and the retry
            // when focus arrives serve the newest value.
            if matches!(self, Self::Pending { .. }) {
                let Self::Pending {
                    offer: pending_offer,
                    payload,
                } = self
                else {
                    unreachable!("checked Pending above");
                };
                if *pending_offer != offer {
                    payload.replace(Arc::clone(&offer));
                    *pending_offer = offer;
                }
                if matches!(ownership, LiveOwnership::Unobservable) {
                    return StorePlan::Deferred;
                }
                // A focused seat exists even though its ownership state is
                // not our token yet; announce the latest pending snapshot now.
                return StorePlan::AnnounceNow {
                    payload: payload.clone(),
                };
            }
            // Foreign client took over, no owner, or unfocused: cannot rely on
            // an in-place swap; try a fresh `set_selection` (which cleanly
            // yields `NoFocus` if unfocused).
            if matches!(ownership, LiveOwnership::NotOwned | LiveOwnership::Foreign) {
                *self = Self::Unowned;
            }
            return StorePlan::AnnounceNow {
                payload: LiveSelectionPayload::new(offer),
            };
        };

        match self {
            Self::Clean {
                token,
                offer: current_offer,
                payload,
                last_announced_at,
            } if *token == live_token => {
                if *current_offer == offer {
                    return StorePlan::Unchanged;
                }
                if !same_native_registration(current_offer, &offer) {
                    // A new high-level source is needed when the advertised
                    // MIME/target set changes (the old wl_data_source keeps
                    // its registered types). Retain previous entries for the
                    // case the compositor rejects this replacement and keeps
                    // serving the old source through the shared payload.
                    return StorePlan::AnnounceNow {
                        payload: replacement_payload(offer, current_offer, payload),
                    };
                }
                if now.saturating_duration_since(*last_announced_at) >= REANNOUNCE_COALESCE_WINDOW {
                    // Normal interactive copy outside a burst: announce
                    // immediately so clipboard managers and XWayland see the
                    // change with zero added latency.
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                // Burst update with the same target set: swap the live payload
                // immediately and coalesce protocol re-announcement onto one
                // trailing flush.
                payload.replace(Arc::clone(&offer));
                let payload = payload.clone();
                let token = *token;
                *self = Self::Dirty {
                    token,
                    offer,
                    payload,
                    flush_at: now + REANNOUNCE_COALESCE_WINDOW,
                };
                StorePlan::CoalescedInPlace
            }
            Self::Dirty {
                token,
                offer: current_offer,
                payload,
                flush_at,
            } if *token == live_token => {
                if *current_offer != offer {
                    if !same_native_registration(current_offer, &offer) {
                        return StorePlan::AnnounceNow {
                            payload: replacement_payload(offer, current_offer, payload),
                        };
                    }
                    payload.replace(Arc::clone(&offer));
                    *current_offer = offer;
                }
                *flush_at = now + REANNOUNCE_COALESCE_WINDOW;
                StorePlan::CoalescedInPlace
            }
            // Either `Unowned`, or Winit reported a different live token (e.g.
            // adopted an earlier source or switched seat): announce a fresh
            // source so our token and payload stay synchronized.
            _ => StorePlan::AnnounceNow {
                payload: LiveSelectionPayload::new(offer),
            },
        }
    }

    fn commit_announced(
        &mut self,
        token: T,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        now: Instant,
    ) {
        *self = Self::Clean {
            token,
            offer,
            payload,
            last_announced_at: now,
        };
    }

    fn defer_unfocused(&mut self, offer: Arc<SelectionOfferData>, payload: LiveSelectionPayload) {
        *self = Self::Pending { offer, payload };
    }

    fn clear(&mut self) {
        *self = Self::Unowned;
    }

    fn local_offer(&mut self, ownership: LiveOwnership<T>) -> Option<Arc<SelectionOfferData>> {
        if matches!(self, Self::Pending { .. }) {
            return match ownership {
                // Another client owns the selection now; the never-announced
                // local offer must not shadow or later steal it.
                LiveOwnership::Foreign => {
                    *self = Self::Unowned;
                    None
                }
                // With no observed foreign owner or without an observable
                // seat, the pending local store remains the answer to local
                // reads until its focused-seat announcement succeeds.
                LiveOwnership::Owned(_) | LiveOwnership::NotOwned | LiveOwnership::Unobservable => {
                    let Self::Pending { offer, .. } = self else {
                        return None;
                    };
                    Some(Arc::clone(offer))
                }
            };
        }
        match ownership {
            LiveOwnership::Owned(_) => match self {
                Self::Clean { offer, .. } | Self::Dirty { offer, .. } => Some(Arc::clone(offer)),
                Self::Unowned | Self::Pending { .. } => None,
            },
            LiveOwnership::NotOwned | LiveOwnership::Foreign => {
                *self = Self::Unowned;
                None
            }
            LiveOwnership::Unobservable => match self {
                Self::Clean { offer, .. } | Self::Dirty { offer, .. } => Some(Arc::clone(offer)),
                Self::Unowned | Self::Pending { .. } => None,
            },
        }
    }

    fn flush_deadline(&self) -> Option<Instant> {
        match self {
            Self::Dirty { flush_at, .. } => Some(*flush_at),
            Self::Unowned | Self::Pending { .. } | Self::Clean { .. } => None,
        }
    }

    fn prepare_pending_flush(&mut self, ownership: LiveOwnership<T>) -> FlushPlan {
        match self {
            Self::Pending { offer, payload } => match ownership {
                LiveOwnership::Foreign => {
                    *self = Self::Unowned;
                    FlushPlan::None
                }
                LiveOwnership::Owned(_) | LiveOwnership::NotOwned | LiveOwnership::Unobservable => {
                    FlushPlan::Announce {
                        offer: Arc::clone(offer),
                        payload: payload.clone(),
                    }
                }
            },
            Self::Unowned | Self::Clean { .. } | Self::Dirty { .. } => FlushPlan::None,
        }
    }

    fn has_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn has_local_offer(&self) -> bool {
        matches!(
            self,
            Self::Pending { .. } | Self::Clean { .. } | Self::Dirty { .. }
        )
    }

    /// Take the local offer when the live compositor ownership proves another
    /// client owns the selection (or our confirmed source vanished). A pending
    /// store never reached the compositor, so `NotOwned` is its normal state;
    /// a foreign owner still supersedes it.
    fn take_lost_offer(&mut self, ownership: LiveOwnership<T>) -> Option<Arc<SelectionOfferData>> {
        let lost = match ownership {
            LiveOwnership::Foreign => match self {
                Self::Pending { offer, .. }
                | Self::Clean { offer, .. }
                | Self::Dirty { offer, .. } => Some(Arc::clone(offer)),
                Self::Unowned => None,
            },
            LiveOwnership::NotOwned => match self {
                Self::Clean { offer, .. } | Self::Dirty { offer, .. } => Some(Arc::clone(offer)),
                Self::Pending { .. } | Self::Unowned => None,
            },
            LiveOwnership::Owned(_) | LiveOwnership::Unobservable => None,
        };
        if lost.is_some() {
            *self = Self::Unowned;
        }
        lost
    }

    fn prepare_flush(&mut self, ownership: LiveOwnership<T>, now: Instant) -> FlushPlan {
        let Self::Dirty {
            token,
            offer,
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
                let offer = Arc::clone(offer);
                let payload = LiveSelectionPayload::new(Arc::clone(&offer));
                FlushPlan::Announce { offer, payload }
            }
            LiveOwnership::Unobservable => {
                // Focus left before the trailing flush fired. The live payload
                // already serves the offer to pasting clients while unfocused;
                // move to `Clean` so `about_to_wait` does not spin waiting for
                // focus to return.
                let token = *token;
                let offer = Arc::clone(offer);
                let payload = payload.clone();
                *self = Self::Clean {
                    token,
                    offer,
                    payload,
                    last_announced_at: now,
                };
                FlushPlan::None
            }
            LiveOwnership::Owned(_) | LiveOwnership::NotOwned | LiveOwnership::Foreign => {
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
            offer,
            payload,
            ..
        } = self
        {
            let token = *token;
            let offer = Arc::clone(offer);
            let payload = payload.clone();
            *self = Self::Clean {
                token,
                offer,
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
    fn slot(&self, selection: WaylandSlot) -> &SelectionSlot<T> {
        match selection {
            WaylandSlot::Clipboard => &self.clipboard,
            WaylandSlot::Primary => &self.primary,
        }
    }

    fn slot_mut(&mut self, selection: WaylandSlot) -> &mut SelectionSlot<T> {
        match selection {
            WaylandSlot::Clipboard => &mut self.clipboard,
            WaylandSlot::Primary => &mut self.primary,
        }
    }

    pub(crate) fn prepare_store(
        &mut self,
        selection: WaylandSlot,
        offer: Arc<SelectionOfferData>,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> StorePlan {
        self.slot_mut(selection)
            .prepare_store(offer, ownership, now)
    }

    pub(crate) fn commit_announced(
        &mut self,
        selection: WaylandSlot,
        token: T,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        now: Instant,
    ) {
        self.slot_mut(selection)
            .commit_announced(token, offer, payload, now);
    }

    pub(crate) fn defer_unfocused(
        &mut self,
        selection: WaylandSlot,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
    ) {
        self.slot_mut(selection).defer_unfocused(offer, payload);
    }

    pub(crate) fn prepare_pending_flush(
        &mut self,
        selection: WaylandSlot,
        ownership: LiveOwnership<T>,
    ) -> FlushPlan {
        self.slot_mut(selection).prepare_pending_flush(ownership)
    }

    pub(crate) fn has_pending(&self, selection: WaylandSlot) -> bool {
        self.slot(selection).has_pending()
    }

    pub(crate) fn has_local_offer(&self, selection: WaylandSlot) -> bool {
        self.slot(selection).has_local_offer()
    }

    pub(crate) fn clear(&mut self, selection: WaylandSlot) {
        self.slot_mut(selection).clear();
    }

    pub(crate) fn local_offer(
        &mut self,
        selection: WaylandSlot,
        ownership: LiveOwnership<T>,
    ) -> Option<Arc<SelectionOfferData>> {
        self.slot_mut(selection).local_offer(ownership)
    }

    /// Return the offer that just lost compositor ownership, clearing the
    /// slot so the loss is reported once.
    pub(crate) fn take_lost_offer(
        &mut self,
        selection: WaylandSlot,
        ownership: LiveOwnership<T>,
    ) -> Option<Arc<SelectionOfferData>> {
        self.slot_mut(selection).take_lost_offer(ownership)
    }

    pub(crate) fn next_flush_deadline(&self) -> Option<Instant> {
        match (
            self.slot(WaylandSlot::Clipboard).flush_deadline(),
            self.slot(WaylandSlot::Primary).flush_deadline(),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(crate) fn prepare_flush(
        &mut self,
        selection: WaylandSlot,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> FlushPlan {
        self.slot_mut(selection).prepare_flush(ownership, now)
    }

    pub(crate) fn settle_unfocused_flush(&mut self, selection: WaylandSlot, now: Instant) {
        self.slot_mut(selection).settle_unfocused_flush(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(text: &str) -> Arc<SelectionOfferData> {
        Arc::new(SelectionOfferData::text(text).expect("text offer"))
    }

    fn local_text(
        state: &mut WaylandSelectionState<u64>,
        selection: WaylandSlot,
        ownership: LiveOwnership<u64>,
    ) -> Option<String> {
        state
            .local_offer(selection, ownership)
            .and_then(|offer| offer.text_payload())
    }

    #[test]
    fn identical_repeat_while_owned_is_zero_traffic_noop() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("same line"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected initial AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, offer("same line"), payload, t0);

        for i in 1..=1_500 {
            let now = t0 + Duration::from_millis(i);
            assert!(matches!(
                state.prepare_store(
                    WaylandSlot::Clipboard,
                    offer("same line"),
                    LiveOwnership::Owned(1),
                    now,
                ),
                StorePlan::Unchanged
            ));
        }
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            local_text(&mut state, WaylandSlot::Clipboard, LiveOwnership::Owned(1)),
            Some("same line".to_owned())
        );
    }

    #[test]
    fn rapid_distinct_burst_coalesces_into_one_initial_and_one_trailing_announce() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let live_payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("line 0"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected initial AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            10,
            offer("line 0"),
            live_payload.clone(),
            t0,
        );

        let mut announces = 1usize;
        for i in 1..1_500u64 {
            let now = t0 + Duration::from_millis(i * 2);
            let text = format!("line {i}");
            match state.prepare_store(
                WaylandSlot::Clipboard,
                offer(&text),
                LiveOwnership::Owned(10),
                now,
            ) {
                StorePlan::CoalescedInPlace | StorePlan::Deferred => {}
                StorePlan::AnnounceNow { .. } => announces += 1,
                StorePlan::Unchanged => panic!("distinct offer must not be Unchanged"),
            }
            assert_eq!(
                live_payload.snapshot().text_payload().as_deref(),
                Some(text.as_str())
            );
        }
        assert_eq!(announces, 1, "entire burst must produce 0 extra announces");
        assert_eq!(
            local_text(&mut state, WaylandSlot::Clipboard, LiveOwnership::Owned(10)),
            Some("line 1499".to_owned())
        );

        let deadline = state
            .next_flush_deadline()
            .expect("dirty burst must arm trailing flush");
        assert!(matches!(
            state.prepare_flush(
                WaylandSlot::Clipboard,
                LiveOwnership::Owned(10),
                deadline - Duration::from_millis(1),
            ),
            FlushPlan::None
        ));

        let (flushed_offer, flushed_payload) =
            match state.prepare_flush(WaylandSlot::Clipboard, LiveOwnership::Owned(10), deadline) {
                FlushPlan::Announce { offer, payload } => (offer, payload),
                other => panic!("expected trailing FlushPlan::Announce, got {other:?}"),
            };
        assert_eq!(flushed_offer.text_payload().as_deref(), Some("line 1499"));
        assert_eq!(
            flushed_payload.snapshot().text_payload().as_deref(),
            Some("line 1499")
        );

        state.commit_announced(
            WaylandSlot::Clipboard,
            11,
            flushed_offer,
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
            WaylandSlot::Clipboard,
            offer("first"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, offer("first"), p1, t0);

        let t1 = t0 + REANNOUNCE_COALESCE_WINDOW;
        let p2 = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("second"),
            LiveOwnership::Owned(1),
            t1,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected immediate AnnounceNow after window, got {other:?}"),
        };
        assert_eq!(p2.snapshot().text_payload().as_deref(), Some("second"));
        state.commit_announced(WaylandSlot::Clipboard, 2, offer("second"), p2, t1);
        assert_eq!(state.next_flush_deadline(), None);
    }

    #[test]
    fn foreign_takeover_cancels_pending_flush_and_never_steals_selection() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("a"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, offer("a"), p1, t0);

        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                offer("b"),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(5),
            ),
            StorePlan::CoalescedInPlace
        ));
        let deadline = state.next_flush_deadline().expect("dirty deadline");

        assert!(matches!(
            state.prepare_flush(WaylandSlot::Clipboard, LiveOwnership::NotOwned, deadline,),
            FlushPlan::None
        ));
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            local_text(&mut state, WaylandSlot::Clipboard, LiveOwnership::NotOwned),
            None
        );
    }

    #[test]
    fn unfocused_trailing_flush_clears_deadline_without_losing_live_payload() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            WaylandSlot::Primary,
            offer("sel1"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(WaylandSlot::Primary, 7, offer("sel1"), p1.clone(), t0);

        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Primary,
                offer("sel2"),
                LiveOwnership::Owned(7),
                t0 + Duration::from_millis(2),
            ),
            StorePlan::CoalescedInPlace
        ));
        let deadline = state.next_flush_deadline().expect("dirty deadline");

        assert!(matches!(
            state.prepare_flush(WaylandSlot::Primary, LiveOwnership::Unobservable, deadline,),
            FlushPlan::None
        ));
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(p1.snapshot().text_payload().as_deref(), Some("sel2"));
        assert_eq!(
            local_text(&mut state, WaylandSlot::Primary, LiveOwnership::Owned(7)),
            Some("sel2".to_owned())
        );
    }

    #[test]
    fn disown_cancels_pending_flush_and_clears_local_text() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        let p1 = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("a"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            _ => unreachable!(),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, offer("a"), p1, t0);
        let _ = state.prepare_store(
            WaylandSlot::Clipboard,
            offer("b"),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(2),
        );
        assert!(state.next_flush_deadline().is_some());

        state.clear(WaylandSlot::Clipboard);
        assert_eq!(state.next_flush_deadline(), None);
        assert_eq!(
            local_text(&mut state, WaylandSlot::Clipboard, LiveOwnership::Owned(1)),
            None
        );
    }

    #[test]
    fn clipboard_and_primary_slots_are_independent_and_report_earliest_deadline() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();

        for (sel, tok) in [(WaylandSlot::Clipboard, 1u64), (WaylandSlot::Primary, 2u64)] {
            let p = match state.prepare_store(sel, offer("init"), LiveOwnership::NotOwned, t0) {
                StorePlan::AnnounceNow { payload } => payload,
                _ => unreachable!(),
            };
            state.commit_announced(sel, tok, offer("init"), p, t0);
        }

        let _ = state.prepare_store(
            WaylandSlot::Primary,
            offer("p-burst"),
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(10),
        );
        let _ = state.prepare_store(
            WaylandSlot::Clipboard,
            offer("c-burst"),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(25),
        );

        assert_eq!(
            state.next_flush_deadline(),
            Some(t0 + Duration::from_millis(10) + REANNOUNCE_COALESCE_WINDOW)
        );
    }

    #[test]
    fn multi_target_offer_identity_preserves_distinct_binary_payloads() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let png = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"\x89PNGfirst"[..])),
            )])
            .unwrap(),
        );
        let png_next = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"\x89PNGnext"[..])),
            )])
            .unwrap(),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            png.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, png, payload.clone(), t0);
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                png_next.clone(),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(1),
            ),
            StorePlan::CoalescedInPlace
        ));
        assert_eq!(payload.snapshot(), png_next);
    }

    #[test]
    fn unfocused_store_is_pending_locally_and_announces_on_focus_retry() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Clipboard, first.clone(), payload.clone());
        assert_eq!(
            local_text(
                &mut state,
                WaylandSlot::Clipboard,
                LiveOwnership::Unobservable
            ),
            Some("first".to_owned())
        );
        assert_eq!(state.next_flush_deadline(), None);

        // A second store while still unfocused replaces the pending offer in
        // place without another protocol attempt.
        let second = offer("second");
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                second.clone(),
                LiveOwnership::Unobservable,
                t0 + Duration::from_millis(1),
            ),
            StorePlan::Deferred
        ));
        assert_eq!(
            local_text(
                &mut state,
                WaylandSlot::Clipboard,
                LiveOwnership::Unobservable
            ),
            Some("second".to_owned())
        );

        let (pending_offer, pending_payload) =
            match state.prepare_pending_flush(WaylandSlot::Clipboard, LiveOwnership::NotOwned) {
                FlushPlan::Announce { offer, payload } => (offer, payload),
                other => panic!("expected pending FlushPlan::Announce, got {other:?}"),
            };
        assert_eq!(pending_offer.text_payload().as_deref(), Some("second"));
        assert_eq!(
            pending_payload.snapshot().text_payload().as_deref(),
            Some("second")
        );

        let t1 = t0 + Duration::from_millis(10);
        state.commit_announced(
            WaylandSlot::Clipboard,
            42,
            pending_offer,
            pending_payload,
            t1,
        );
        assert!(matches!(
            state.prepare_pending_flush(WaylandSlot::Clipboard, LiveOwnership::NotOwned),
            FlushPlan::None
        ));
        assert_eq!(
            local_text(&mut state, WaylandSlot::Clipboard, LiveOwnership::Owned(42)),
            Some("second".to_owned())
        );
    }

    #[test]
    fn target_set_change_announces_a_fresh_source_during_a_burst() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let text = offer("hello");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            text.clone(),
            LiveOwnership::Owned(1),
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, text, payload, t0);

        let png = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"\x89PNG"[..])),
            )])
            .unwrap(),
        );
        match state.prepare_store(
            WaylandSlot::Clipboard,
            png.clone(),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => assert_eq!(payload.snapshot(), png),
            other => panic!("target-set change must announce a fresh source, got {other:?}"),
        }
    }

    #[test]
    fn pending_store_announces_when_an_observable_seat_is_available() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Clipboard, first, payload);

        let next = offer("next");
        match state.prepare_store(
            WaylandSlot::Clipboard,
            next.clone(),
            LiveOwnership::NotOwned,
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => {
                assert_eq!(payload.snapshot(), next);
            }
            other => panic!("observable seat must attempt announcement, got {other:?}"),
        }
    }

    #[test]
    fn pending_offer_yields_to_observed_foreign_owner() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let pending = offer("pending");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            pending.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Clipboard, pending, payload);
        assert!(matches!(
            state.local_offer(WaylandSlot::Clipboard, LiveOwnership::Foreign),
            None
        ));
        assert!(matches!(
            state.prepare_pending_flush(WaylandSlot::Clipboard, LiveOwnership::NotOwned),
            FlushPlan::None
        ));
    }

    #[test]
    fn focus_retry_drops_pending_offer_observed_as_foreign() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let pending = offer("pending");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            pending.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Clipboard, pending, payload);
        assert!(matches!(
            state.prepare_pending_flush(WaylandSlot::Clipboard, LiveOwnership::Foreign),
            FlushPlan::None
        ));
        assert!(!state.has_pending(WaylandSlot::Clipboard));
    }

    #[test]
    fn retained_offer_history_is_deduplicated_by_native_registration() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let png = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"png"[..])),
            )])
            .unwrap(),
        );
        let jpeg = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/jpeg").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"jpg"[..])),
            )])
            .unwrap(),
        );
        let mut payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            png.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, png.clone(), payload, t0);
        let mut token = 1;
        for step in 1..=32u64 {
            token += 1;
            let next = if step % 2 == 0 {
                png.clone()
            } else {
                jpeg.clone()
            };
            payload = match state.prepare_store(
                WaylandSlot::Clipboard,
                next.clone(),
                LiveOwnership::Owned(token - 1),
                t0 + Duration::from_millis(step),
            ) {
                StorePlan::AnnounceNow { payload } => payload,
                other => panic!("target set change must announce, got {other:?}"),
            };
            assert!(
                payload.retained().len() <= 1,
                "retained history must deduplicate by registration"
            );
            state.commit_announced(
                WaylandSlot::Clipboard,
                token,
                next,
                payload.clone(),
                t0 + Duration::from_millis(step),
            );
        }
    }

    #[test]
    fn changing_bytes_to_typed_entry_reannounces_same_target_name() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let bytes_offer = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"png"[..])),
            )])
            .unwrap(),
        );
        let typed_offer = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Int16(7),
            )])
            .unwrap(),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            bytes_offer.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, bytes_offer, payload, t0);
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                typed_offer.clone(),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(1),
            ),
            StorePlan::AnnounceNow { .. }
        ));
    }

    #[test]
    fn disown_clears_a_pending_unfocused_offer() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let pending = offer("pending");
        let payload = match state.prepare_store(
            WaylandSlot::Primary,
            pending.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Primary, pending, payload);
        state.clear(WaylandSlot::Primary);
        assert!(matches!(
            state.prepare_pending_flush(WaylandSlot::Primary, LiveOwnership::NotOwned),
            FlushPlan::None
        ));
        assert_eq!(
            local_text(
                &mut state,
                WaylandSlot::Primary,
                LiveOwnership::Unobservable
            ),
            None
        );
    }

    #[test]
    fn lost_offer_is_reported_once_on_foreign_takeover_or_vanished_source() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer("owned"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(WaylandSlot::Clipboard, 1, offer("owned"), payload, t0);
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "unfocused ownership is unknown, not lost"
        );
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Foreign)
                .is_some()
        );
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Foreign)
                .is_none(),
            "loss must be reported once"
        );
        assert!(state.has_local_offer(WaylandSlot::Clipboard) == false);

        let pending_payload = match state.prepare_store(
            WaylandSlot::Primary,
            offer("pending"),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Primary, offer("pending"), pending_payload);
        assert!(
            state
                .take_lost_offer(WaylandSlot::Primary, LiveOwnership::NotOwned)
                .is_none(),
            "an unannounced pending store does not lose compositor ownership"
        );
        assert!(
            state
                .take_lost_offer(WaylandSlot::Primary, LiveOwnership::Foreign)
                .is_some(),
            "a foreign owner supersedes a pending store"
        );
    }
}
