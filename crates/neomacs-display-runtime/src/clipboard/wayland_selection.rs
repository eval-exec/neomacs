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

#[cfg(target_os = "linux")]
use neomacs_display_protocol::SelectionError;
use neomacs_display_protocol::{SelectionGeneration, SelectionOfferData};
use std::sync::atomic::{AtomicU64, Ordering};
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
    #[cfg(target_os = "linux")]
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
}

impl LiveSelectionPayload {
    pub(crate) fn new(offer: Arc<SelectionOfferData>) -> Self {
        Self {
            offer: Arc::new(RwLock::new(offer)),
        }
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

/// Shared current selection generation for a Wayland slot.
///
/// When a replacement offer with a different MIME set is rejected by the
/// compositor, the older `wl_data_source` remains live while Lisp has already
/// advanced to the newer generation. Sharing the slot's current generation
/// allows a surviving dynamic source to refresh against Lisp's live selection
/// instead of failing on its stale creation generation, while clearing on
/// disown or confirmed loss ensures retired sources decline.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveSelectionGeneration {
    generation: Arc<AtomicU64>,
}

impl LiveSelectionGeneration {
    pub(crate) fn set(&self, generation: SelectionGeneration) {
        self.generation.store(generation.value(), Ordering::Release);
    }

    pub(crate) fn clear(&self) {
        self.generation
            .store(SelectionGeneration::UNSPECIFIED.value(), Ordering::Release);
    }

    pub(crate) fn current(&self) -> SelectionGeneration {
        SelectionGeneration::new(self.generation.load(Ordering::Acquire))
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

/// Settlement event for one outgoing source token.
///
/// This mirrors Winit's `SelectionEvent` without coupling the state machine
/// to the Wayland backend type. Each token is settled once as `Accepted` or
/// `Rejected`; a token accepted earlier can later be reported `Lost`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotEvent<T> {
    Accepted(T),
    Rejected { token: T, surviving: Option<T> },
    Lost(T),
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

/// The compositor-visible source owned for one selection slot.
#[derive(Debug)]
enum SourceState<T> {
    Unowned,
    /// The user stored an offer while Wayland had no focused seat serial yet.
    /// No compositor source exists, but local reads serve the latest offer and
    /// a focused-seat retry announces it once a serial arrives.
    /// `confirmed_predecessor` preserves the confirmed source token that was
    /// live before focus left, so a same-seat retry preserves confirmed
    /// ownership without conflating another seat's token.
    Pending {
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        confirmed_predecessor: Option<T>,
    },
    Live {
        token: T,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        last_announced_at: Instant,
    },
    /// An announcement has not been confirmed on the current seat yet.
    /// `pending_predecessor` carries the focused seat's prior live token when
    /// it was not already known to be confirmed, so a subsequent `Accepted` or
    /// `Lost` for that predecessor upgrades or reports confirmed loss for this
    /// seat without conflating another seat.
    Unconfirmed {
        token: T,
        pending_predecessor: Option<T>,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        last_announced_at: Instant,
    },
    /// A replacement candidate was rejected while an earlier confirmed source
    /// remains live on the rejecting seat; `surviving` carries the surviving
    /// token from Winit's `SelectionEvent::Rejected` settlement so unrelated
    /// losses from another seat are ignored and its own loss still clears the
    /// slot.
    Rejected {
        surviving: T,
    },
    /// A pending replacement on a seat whose prior token (`predecessor`) was
    /// not yet known to be confirmed was rejected with no survivor (e.g. seat
    /// removal emits `Rejected(B, None)` before `Lost(A)`). Watching only
    /// `predecessor` reports loss if `predecessor` was confirmed (`Lost(A)`),
    /// and remains silent if `predecessor` was never confirmed.
    AwaitingPredecessorLoss {
        predecessor: T,
    },
    /// The compositor cancelled or removed this confirmed source.
    Lost,
    Dirty {
        token: T,
        confirmed: bool,
        pending_predecessor: Option<T>,
        offer: Arc<SelectionOfferData>,
        payload: LiveSelectionPayload,
        flush_at: Instant,
    },
}

/// Local desired value plus the source state that currently serves it.
///
/// The local offer is GNU's `Vselection_alist` view: it remains the newest
/// stored value even if the compositor rejected a replacement source. Source
/// state tracks only the negotiated Wayland source and its token; settlement
/// events from Winit reconcile the two without retaining old payloads.
#[derive(Debug)]
struct SelectionSlot<T> {
    source: SourceState<T>,
    local: Option<Arc<SelectionOfferData>>,
    live_generation: LiveSelectionGeneration,
}

impl<T> Default for SelectionSlot<T> {
    fn default() -> Self {
        Self {
            source: SourceState::Unowned,
            local: None,
            live_generation: LiveSelectionGeneration::default(),
        }
    }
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

/// Sibling MIME spellings that Winit's former `TypeHint` expansion
/// advertised for one known target family and whose bytes `serve_offer_bytes`
/// can still serve through the hint fallback. Exact spellings are registered
/// first; these aliases follow and never replace an explicit entry.
fn compatible_target_aliases(target: &str) -> &'static [&'static str] {
    match target {
        "image/jpeg" | "image/pjpeg" => &["image/jpeg", "image/pjpeg"],
        "audio/wav" | "audio/wave" | "audio/x-wav" | "audio/vnd.wav" | "audio/vnd.wave" => &[
            "audio/wav",
            "audio/wave",
            "audio/x-wav",
            "audio/vnd.wav",
            "audio/vnd.wave",
        ],
        "text/html" | "text/html;charset=utf-8" => &["text/html", "text/html;charset=utf-8"],
        _ => &[],
    }
}

/// Priority rank for advertising outgoing Wayland MIME targets.
///
/// Wayland compositors and clipboard managers (such as Weston's built-in
/// `libweston/clipboard.c`, which caches only a source's first offered MIME)
/// inspect offered MIME types in preference order. Canonical Wayland UTF-8
/// text MIMEs must therefore precede legacy X11 text atoms (`COMPOUND_TEXT`,
/// `STRING`, `TEXT`, `C_STRING`), and UTF-8-parameterized MIME spellings
/// (`text/html;charset=utf-8`) precede bare siblings (`text/html`). Sorting
/// exact targets by `(registration_priority, name)` also keeps wire order
/// deterministic across equivalent reordered target sets.
fn registration_priority(target: &str) -> u8 {
    match target {
        "text/plain;charset=utf-8" => 0,
        "UTF8_STRING" => 1,
        "text/plain" => 2,
        "STRING" | "TEXT" | "COMPOUND_TEXT" | "C_STRING" => 5,
        _ if target.contains(";charset=utf-8") => 3,
        _ => 4,
    }
}

/// Exact target spellings registered for an outgoing Wayland source.
///
/// Every byte-bearing target is advertised under its own target spelling so
/// custom MIME targets survive the transport unchanged. Known target families
/// keep the compatible aliases Winit's hint expansion used to advertise, but
/// only when the send path can actually serve them: plain-text aliases follow
/// the decoded-text encoding rules (`text/plain` requires ASCII), while
/// non-text aliases are always served from the family's bytes.
pub(crate) fn native_registration_targets(
    offer: &SelectionOfferData,
) -> Vec<neomacs_display_protocol::SelectionTarget> {
    use neomacs_display_protocol::SelectionTarget;

    let servable_text = plaintext_utf8_servable(offer);
    let decoded_text = offer.decoded_text();
    let mut has_text_target = false;
    let mut exact_targets: Vec<&SelectionTarget> = Vec::new();
    for entry in offer.entries() {
        if !matches!(
            entry.data(),
            neomacs_display_protocol::SelectionData::Bytes(_)
        ) {
            continue;
        }
        let target = entry.advertised();
        exact_targets.push(target);
        if target_type_hint(target.as_str()) == Some(winit::data_transfer::TypeHint::Plaintext) {
            has_text_target = true;
        }
    }
    // Deterministic Wayland preference order for equivalent target sets:
    // canonical Wayland UTF-8 text MIMEs first, then non-legacy exact targets
    // and their compatible aliases, then legacy X11 text atoms last.
    exact_targets.sort_by(|left, right| {
        registration_priority(left.as_str())
            .cmp(&registration_priority(right.as_str()))
            .then_with(|| left.as_str().cmp(right.as_str()))
    });

    let mut targets: Vec<SelectionTarget> = Vec::with_capacity(exact_targets.len() + 3);
    fn push_target(targets: &mut Vec<SelectionTarget>, target: &SelectionTarget) {
        if !targets.contains(target) {
            targets.push(target.clone());
        }
    }
    fn push_name(targets: &mut Vec<SelectionTarget>, name: &str) {
        if !targets.iter().any(|existing| existing.as_str() == name)
            && let Ok(target) = SelectionTarget::new(name)
        {
            targets.push(target);
        }
    }

    if has_text_target && servable_text {
        push_name(&mut targets, "text/plain;charset=utf-8");
        push_name(&mut targets, "UTF8_STRING");
        // Bare text/plain is served only for ASCII decoded producer text or
        // when the offer explicitly includes a byte-bearing text/plain entry.
        if decoded_text.is_some_and(str::is_ascii)
            || exact_targets
                .iter()
                .any(|target| target.as_str() == "text/plain")
        {
            push_name(&mut targets, "text/plain");
        }
    }
    for &target in &exact_targets {
        if registration_priority(target.as_str()) < 5 {
            push_target(&mut targets, target);
        }
    }
    for &target in &exact_targets {
        for alias in compatible_target_aliases(target.as_str()) {
            push_name(&mut targets, alias);
        }
    }
    for &target in &exact_targets {
        if registration_priority(target.as_str()) >= 5 {
            push_target(&mut targets, target);
        }
    }
    targets
}

fn same_native_registration(left: &SelectionOfferData, right: &SelectionOfferData) -> bool {
    let left = native_registration_targets(left);
    let right = native_registration_targets(right);
    left.len() == right.len() && left.iter().all(|target| right.contains(target))
}

impl<T: Copy + Eq> SelectionSlot<T> {
    fn set_local(&mut self, offer: Arc<SelectionOfferData>) {
        self.live_generation.set(offer.generation());
        self.local = Some(offer);
    }

    fn clear_local(&mut self) -> Option<Arc<SelectionOfferData>> {
        self.live_generation.clear();
        self.local.take()
    }

    fn live_generation(&self) -> LiveSelectionGeneration {
        self.live_generation.clone()
    }

    fn prepare_store(
        &mut self,
        offer: Arc<SelectionOfferData>,
        ownership: LiveOwnership<T>,
        now: Instant,
    ) -> StorePlan {
        let LiveOwnership::Owned(live_token) = ownership else {
            if matches!(self.source, SourceState::Pending { .. }) {
                // A foreign owner supersedes the never-announced pending
                // store; announce the new offer through a fresh payload.
                if matches!(ownership, LiveOwnership::Foreign) {
                    self.source = SourceState::Unowned;
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                let deferred_local =
                    matches!(ownership, LiveOwnership::Unobservable).then(|| Arc::clone(&offer));
                let announcement = {
                    let SourceState::Pending {
                        offer: pending_offer,
                        payload,
                        ..
                    } = &mut self.source
                    else {
                        unreachable!("checked Pending above");
                    };
                    if *pending_offer != offer || pending_offer.generation() != offer.generation() {
                        payload.replace(Arc::clone(&offer));
                        *pending_offer = offer;
                    }
                    payload.clone()
                };
                if let Some(local) = deferred_local {
                    self.set_local(local);
                    return StorePlan::Deferred;
                }
                return StorePlan::AnnounceNow {
                    payload: announcement,
                };
            }
            // Foreign client took over, no owner, or unfocused: cannot rely on
            // an in-place swap; try a fresh `set_selection` (which cleanly
            // yields `NoFocus` if unfocused).
            if matches!(ownership, LiveOwnership::NotOwned | LiveOwnership::Foreign) {
                self.source = SourceState::Unowned;
            }
            return StorePlan::AnnounceNow {
                payload: LiveSelectionPayload::new(offer),
            };
        };

        match &mut self.source {
            SourceState::Live {
                token,
                offer: current_offer,
                payload,
                last_announced_at,
            } if *token == live_token => {
                if *current_offer == offer {
                    if current_offer.generation() != offer.generation() {
                        payload.replace(Arc::clone(&offer));
                        *current_offer = Arc::clone(&offer);
                        self.set_local(offer);
                    }
                    return StorePlan::Unchanged;
                }
                if !same_native_registration(current_offer, &offer) {
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                if now.saturating_duration_since(*last_announced_at) >= REANNOUNCE_COALESCE_WINDOW {
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                payload.replace(Arc::clone(&offer));
                let payload = payload.clone();
                let token = *token;
                self.set_local(Arc::clone(&offer));
                self.source = SourceState::Dirty {
                    token,
                    confirmed: true,
                    pending_predecessor: None,
                    offer,
                    payload,
                    flush_at: now + REANNOUNCE_COALESCE_WINDOW,
                };
                StorePlan::CoalescedInPlace
            }
            SourceState::Unconfirmed {
                token,
                pending_predecessor,
                offer: current_offer,
                payload,
                last_announced_at,
            } if *token == live_token => {
                if *current_offer == offer {
                    if current_offer.generation() != offer.generation() {
                        payload.replace(Arc::clone(&offer));
                        *current_offer = Arc::clone(&offer);
                        self.set_local(offer);
                    }
                    return StorePlan::Unchanged;
                }
                if !same_native_registration(current_offer, &offer) {
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                if now.saturating_duration_since(*last_announced_at) >= REANNOUNCE_COALESCE_WINDOW {
                    return StorePlan::AnnounceNow {
                        payload: LiveSelectionPayload::new(offer),
                    };
                }
                payload.replace(Arc::clone(&offer));
                let payload = payload.clone();
                let token = *token;
                let pending_predecessor = *pending_predecessor;
                self.set_local(Arc::clone(&offer));
                self.source = SourceState::Dirty {
                    token,
                    confirmed: false,
                    pending_predecessor,
                    offer,
                    payload,
                    flush_at: now + REANNOUNCE_COALESCE_WINDOW,
                };
                StorePlan::CoalescedInPlace
            }
            SourceState::Dirty {
                token,
                offer: current_offer,
                payload,
                flush_at,
                ..
            } if *token == live_token => {
                let updated_local = if *current_offer != offer {
                    if !same_native_registration(current_offer, &offer) {
                        return StorePlan::AnnounceNow {
                            payload: LiveSelectionPayload::new(offer),
                        };
                    }
                    payload.replace(Arc::clone(&offer));
                    *current_offer = Arc::clone(&offer);
                    Some(offer)
                } else if current_offer.generation() != offer.generation() {
                    payload.replace(Arc::clone(&offer));
                    *current_offer = Arc::clone(&offer);
                    Some(offer)
                } else {
                    None
                };
                *flush_at = now + REANNOUNCE_COALESCE_WINDOW;
                if let Some(local) = updated_local {
                    self.set_local(local);
                }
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
        ownership: LiveOwnership<T>,
        now: Instant,
    ) {
        let same_seat_confirmed = match (&self.source, ownership) {
            (
                SourceState::Live { token: current, .. }
                | SourceState::Dirty {
                    token: current,
                    confirmed: true,
                    ..
                },
                LiveOwnership::Owned(live_token),
            ) => *current == live_token,
            (SourceState::Rejected { surviving }, LiveOwnership::Owned(live_token)) => {
                *surviving == live_token
            }
            (
                SourceState::Pending {
                    confirmed_predecessor: Some(prev),
                    ..
                },
                LiveOwnership::Owned(live_token),
            ) => *prev == live_token,
            _ => false,
        };
        let pending_predecessor = if same_seat_confirmed {
            None
        } else {
            match ownership {
                LiveOwnership::Owned(live_token) => Some(live_token),
                LiveOwnership::NotOwned | LiveOwnership::Foreign | LiveOwnership::Unobservable => {
                    None
                }
            }
        };
        self.set_local(Arc::clone(&offer));
        self.source = if same_seat_confirmed {
            SourceState::Live {
                token,
                offer,
                payload,
                last_announced_at: now,
            }
        } else {
            SourceState::Unconfirmed {
                token,
                pending_predecessor,
                offer,
                payload,
                last_announced_at: now,
            }
        };
    }

    fn defer_unfocused(&mut self, offer: Arc<SelectionOfferData>, payload: LiveSelectionPayload) {
        let confirmed_predecessor = match &self.source {
            SourceState::Live { token, .. }
            | SourceState::Dirty {
                token,
                confirmed: true,
                ..
            } => Some(*token),
            SourceState::Rejected { surviving } => Some(*surviving),
            SourceState::Pending {
                confirmed_predecessor,
                ..
            } => *confirmed_predecessor,
            SourceState::Unconfirmed { .. }
            | SourceState::Dirty {
                confirmed: false, ..
            }
            | SourceState::AwaitingPredecessorLoss { .. }
            | SourceState::Lost
            | SourceState::Unowned => None,
        };
        self.set_local(Arc::clone(&offer));
        self.source = SourceState::Pending {
            offer,
            payload,
            confirmed_predecessor,
        };
    }

    fn clear(&mut self) {
        self.source = SourceState::Unowned;
        self.clear_local();
    }

    fn local_offer(&mut self, ownership: LiveOwnership<T>) -> Option<Arc<SelectionOfferData>> {
        if matches!(ownership, LiveOwnership::Foreign) {
            self.source = SourceState::Unowned;
            self.clear_local();
            return None;
        }
        if matches!(ownership, LiveOwnership::NotOwned)
            && !matches!(self.source, SourceState::Pending { .. })
        {
            self.source = SourceState::Unowned;
            self.clear_local();
            return None;
        }
        self.local.clone()
    }

    fn flush_deadline(&self) -> Option<Instant> {
        match &self.source {
            SourceState::Dirty { flush_at, .. } => Some(*flush_at),
            _ => None,
        }
    }

    fn prepare_pending_flush(&mut self, ownership: LiveOwnership<T>) -> FlushPlan {
        let SourceState::Pending { offer, payload, .. } = &self.source else {
            return FlushPlan::None;
        };
        match ownership {
            LiveOwnership::Foreign => {
                self.source = SourceState::Unowned;
                self.clear_local();
                FlushPlan::None
            }
            LiveOwnership::Owned(_) | LiveOwnership::NotOwned | LiveOwnership::Unobservable => {
                FlushPlan::Announce {
                    offer: Arc::clone(offer),
                    payload: payload.clone(),
                }
            }
        }
    }

    fn has_pending(&self) -> bool {
        matches!(self.source, SourceState::Pending { .. })
    }

    fn has_local_offer(&self) -> bool {
        self.local.is_some()
    }

    /// Take the local offer when compositor ownership proves another client
    /// owns the selection, our confirmed source vanished, or Winit already
    /// settled the current source as lost. A confirmed `Lost` event is
    /// authoritative even when the seat is unfocused (`Unobservable`); a
    /// pending store never reached the compositor, so `NotOwned` is its
    /// normal state and a foreign owner still supersedes it.
    fn take_lost_offer(&mut self, ownership: LiveOwnership<T>) -> Option<Arc<SelectionOfferData>> {
        if matches!(self.source, SourceState::Lost) {
            let lost = self.clear_local();
            self.source = SourceState::Unowned;
            return lost;
        }
        let lost = match ownership {
            LiveOwnership::Foreign => match &self.source {
                SourceState::Pending { .. }
                | SourceState::Live { .. }
                | SourceState::Unconfirmed { .. }
                | SourceState::Dirty { .. }
                | SourceState::Rejected { .. }
                | SourceState::AwaitingPredecessorLoss { .. } => self.local.clone(),
                SourceState::Lost | SourceState::Unowned => None,
            },
            LiveOwnership::NotOwned => match &self.source {
                SourceState::Live { .. }
                | SourceState::Dirty {
                    confirmed: true, ..
                }
                | SourceState::Rejected { .. } => self.local.clone(),
                SourceState::Pending { .. }
                | SourceState::Unconfirmed { .. }
                | SourceState::Dirty {
                    confirmed: false, ..
                }
                | SourceState::AwaitingPredecessorLoss { .. }
                | SourceState::Lost
                | SourceState::Unowned => None,
            },
            LiveOwnership::Owned(_) | LiveOwnership::Unobservable => None,
        };
        if lost.is_some() {
            self.source = SourceState::Unowned;
            self.clear_local();
        }
        lost
    }

    fn prepare_flush(&mut self, ownership: LiveOwnership<T>, now: Instant) -> FlushPlan {
        let SourceState::Dirty {
            token,
            confirmed,
            pending_predecessor,
            offer,
            payload,
            flush_at,
        } = &self.source
        else {
            return FlushPlan::None;
        };
        if now < *flush_at {
            return FlushPlan::None;
        }
        let token = *token;
        let confirmed = *confirmed;
        let pending_predecessor = *pending_predecessor;
        let offer = Arc::clone(offer);
        let payload = payload.clone();
        match ownership {
            LiveOwnership::Owned(live_token) if live_token == token => {
                let announce_payload = LiveSelectionPayload::new(Arc::clone(&offer));
                FlushPlan::Announce {
                    offer,
                    payload: announce_payload,
                }
            }
            LiveOwnership::Unobservable => {
                // Focus left before the trailing flush fired. The live payload
                // already serves the offer to pasting clients while unfocused;
                // drop the deadline so `about_to_wait` does not spin waiting
                // for focus to return.
                self.source = if confirmed {
                    SourceState::Live {
                        token,
                        offer,
                        payload,
                        last_announced_at: now,
                    }
                } else {
                    SourceState::Unconfirmed {
                        token,
                        pending_predecessor,
                        offer,
                        payload,
                        last_announced_at: now,
                    }
                };
                FlushPlan::None
            }
            LiveOwnership::Owned(_) | LiveOwnership::NotOwned | LiveOwnership::Foreign => {
                // Ownership changed or a foreign client took over before the
                // trailing flush fired; never steal the selection back.
                self.source = SourceState::Unowned;
                self.clear_local();
                FlushPlan::None
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn settle_unfocused_flush(&mut self, now: Instant) {
        let SourceState::Dirty {
            token,
            confirmed,
            pending_predecessor,
            offer,
            payload,
            ..
        } = &self.source
        else {
            return;
        };
        let token = *token;
        let confirmed = *confirmed;
        let pending_predecessor = *pending_predecessor;
        let offer = Arc::clone(offer);
        let payload = payload.clone();
        self.source = if confirmed {
            SourceState::Live {
                token,
                offer,
                payload,
                last_announced_at: now,
            }
        } else {
            SourceState::Unconfirmed {
                token,
                pending_predecessor,
                offer,
                payload,
                last_announced_at: now,
            }
        };
    }

    fn process_event(&mut self, event: SlotEvent<T>) {
        match event {
            SlotEvent::Accepted(token) => match &mut self.source {
                SourceState::Unconfirmed {
                    token: current,
                    pending_predecessor,
                    ..
                } if *current == token || *pending_predecessor == Some(token) => {
                    let SourceState::Unconfirmed {
                        token,
                        offer,
                        payload,
                        last_announced_at,
                        ..
                    } = std::mem::replace(&mut self.source, SourceState::Unowned)
                    else {
                        unreachable!("checked Unconfirmed above");
                    };
                    self.source = SourceState::Live {
                        token,
                        offer,
                        payload,
                        last_announced_at,
                    };
                }
                SourceState::Dirty {
                    token: current,
                    confirmed,
                    pending_predecessor,
                    ..
                } if *current == token || *pending_predecessor == Some(token) => {
                    *confirmed = true;
                    *pending_predecessor = None;
                }
                _ => {}
            },
            SlotEvent::Rejected { token, surviving } => match &self.source {
                SourceState::Live { token: current, .. }
                | SourceState::Dirty {
                    token: current,
                    confirmed: true,
                    ..
                } if *current == token => {
                    // When a confirmed source existed on this seat and Winit
                    // rejects the replacement with no surviving source (e.g.
                    // seat removal or earlier loss), confirmed ownership on
                    // this seat is gone and must be reported once.
                    self.source = match surviving {
                        Some(surviving) => SourceState::Rejected { surviving },
                        None => SourceState::Lost,
                    };
                }
                SourceState::Unconfirmed {
                    token: current,
                    pending_predecessor,
                    ..
                }
                | SourceState::Dirty {
                    token: current,
                    confirmed: false,
                    pending_predecessor,
                    ..
                } if *current == token => {
                    let predecessor = *pending_predecessor;
                    self.source = match surviving {
                        Some(surviving) => SourceState::Rejected { surviving },
                        None => match predecessor {
                            Some(predecessor) => {
                                SourceState::AwaitingPredecessorLoss { predecessor }
                            }
                            None => SourceState::Unowned,
                        },
                    };
                }
                _ => {}
            },
            SlotEvent::Lost(token) => match &mut self.source {
                SourceState::Live { token: current, .. }
                | SourceState::Unconfirmed { token: current, .. }
                | SourceState::Dirty { token: current, .. }
                    if *current == token =>
                {
                    self.source = SourceState::Lost;
                }
                SourceState::Rejected { surviving } if *surviving == token => {
                    self.source = SourceState::Lost;
                }
                SourceState::AwaitingPredecessorLoss { predecessor } if *predecessor == token => {
                    self.source = SourceState::Lost;
                }
                // Winit only emits `Lost` for a confirmed source in `current`.
                // Receiving `Lost` for our focused seat's `pending_predecessor`
                // proves that predecessor was confirmed on this seat: if the
                // replacement is subsequently accepted, no loss is reported; if
                // it is rejected with no survivor, `Live` reports the loss.
                SourceState::Unconfirmed {
                    pending_predecessor,
                    ..
                } if *pending_predecessor == Some(token) => {
                    let SourceState::Unconfirmed {
                        token,
                        offer,
                        payload,
                        last_announced_at,
                        ..
                    } = std::mem::replace(&mut self.source, SourceState::Unowned)
                    else {
                        unreachable!("checked Unconfirmed above");
                    };
                    self.source = SourceState::Live {
                        token,
                        offer,
                        payload,
                        last_announced_at,
                    };
                }
                SourceState::Dirty {
                    confirmed,
                    pending_predecessor,
                    ..
                } if *pending_predecessor == Some(token) => {
                    *confirmed = true;
                    *pending_predecessor = None;
                }
                _ => {}
            },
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
            clipboard: SelectionSlot::default(),
            primary: SelectionSlot::default(),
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
        ownership: LiveOwnership<T>,
        now: Instant,
    ) {
        self.slot_mut(selection)
            .commit_announced(token, offer, payload, ownership, now);
    }

    pub(crate) fn live_generation(&self, selection: WaylandSlot) -> LiveSelectionGeneration {
        self.slot(selection).live_generation()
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

    pub(crate) fn process_event(&mut self, selection: WaylandSlot, event: SlotEvent<T>) {
        self.slot_mut(selection).process_event(event);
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

    #[cfg(target_os = "linux")]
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("same line"),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );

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
            LiveOwnership::NotOwned,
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
            LiveOwnership::Owned(10),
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("first"),
            p1,
            LiveOwnership::NotOwned,
            t0,
        );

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
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            offer("second"),
            p2,
            LiveOwnership::Owned(1),
            t1,
        );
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("a"),
            p1,
            LiveOwnership::NotOwned,
            t0,
        );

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
        state.commit_announced(
            WaylandSlot::Primary,
            7,
            offer("sel1"),
            p1.clone(),
            LiveOwnership::NotOwned,
            t0,
        );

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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("a"),
            p1,
            LiveOwnership::NotOwned,
            t0,
        );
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
            state.commit_announced(sel, tok, offer("init"), p, LiveOwnership::NotOwned, t0);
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            png,
            payload.clone(),
            LiveOwnership::NotOwned,
            t0,
        );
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
            LiveOwnership::NotOwned,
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            text,
            payload,
            LiveOwnership::Owned(1),
            t0,
        );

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
    fn native_registration_targets_keep_exact_custom_targets_and_text_aliases() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };

        let text = SelectionOfferData::text("hello").expect("text offer");
        let names: Vec<String> = native_registration_targets(&text)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "STRING",
                "TEXT",
            ],
            "Wayland UTF-8 text MIMEs must precede legacy X11 atoms so compositors/clipboard managers (e.g. Weston libweston/clipboard.c) cache UTF-8"
        );

        // Emacs's default `selection-converter-alist` lists legacy X11 atoms
        // (TEXT, COMPOUND_TEXT, STRING) before UTF8_STRING and text/plain;charset=utf-8.
        // Wayland registration must still advertise text/plain;charset=utf-8 first.
        let emacs_order = SelectionOfferData::new_with_decoded_text(
            [
                "TEXT",
                "COMPOUND_TEXT",
                "STRING",
                "UTF8_STRING",
                "text/plain",
                "text/plain;charset=utf-8",
            ]
            .into_iter()
            .map(|target| {
                SelectionOfferEntry::new(
                    SelectionTarget::new(target).unwrap(),
                    None,
                    SelectionData::Bytes(SelectionBytes::new(&b"neomacs-own-kill"[..])),
                )
            })
            .collect(),
            Some("neomacs-own-kill".to_owned()),
        )
        .unwrap();
        let names: Vec<String> = native_registration_targets(&emacs_order)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "COMPOUND_TEXT",
                "STRING",
                "TEXT",
            ]
        );

        let custom = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("application/x-neomacs-custom").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(&b"custom"[..])),
        )])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&custom)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["application/x-neomacs-custom"]);

        // Non-UTF-8 text keeps its exact legacy target (served verbatim) but
        // must not advertise synthesized UTF-8 aliases.
        let latin1 = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("STRING").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(&[0xe9][..])),
        )])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&latin1)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["STRING"]);

        // Decoded producer text makes the UTF-8 family servable, prioritized
        // ahead of the legacy X11 STRING atom on Wayland.
        let decoded = SelectionOfferData::new_with_decoded_text(
            vec![SelectionOfferEntry::new(
                SelectionTarget::new("STRING").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&[0xe9][..])),
            )],
            Some("\u{e9}".to_owned()),
        )
        .unwrap();
        let names: Vec<String> = native_registration_targets(&decoded)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(
            names,
            vec!["text/plain;charset=utf-8", "UTF8_STRING", "STRING"],
            "bare text/plain is not advertised for non-ASCII decoded text"
        );

        // ASCII decoded text can serve bare text/plain as well.
        let ascii = SelectionOfferData::new_with_decoded_text(
            vec![SelectionOfferEntry::new(
                SelectionTarget::new("STRING").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"hi"[..])),
            )],
            Some("hi".to_owned()),
        )
        .unwrap();
        let names: Vec<String> = native_registration_targets(&ascii)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "STRING",
            ]
        );

        // Known image/audio families keep the sibling spellings Winit's hint
        // expansion advertised, with exact spellings first.
        let pjpeg = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("image/pjpeg").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(&b"jpg"[..])),
        )])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&pjpeg)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["image/pjpeg", "image/jpeg"]);

        let xwav = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("audio/x-wav").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(&b"wav"[..])),
        )])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&xwav)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names[0], "audio/x-wav");
        for alias in ["audio/wav", "audio/wave", "audio/vnd.wav", "audio/vnd.wave"] {
            assert!(names.iter().any(|name| name == alias), "missing {alias}");
        }

        // Explicit sibling entries stay distinct exact entries; aliases do
        // not duplicate or replace them.
        let explicit = SelectionOfferData::new(vec![
            SelectionOfferEntry::new(
                SelectionTarget::new("image/jpeg").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"jpeg"[..])),
            ),
            SelectionOfferEntry::new(
                SelectionTarget::new("image/pjpeg").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"pjpeg"[..])),
            ),
        ])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&explicit)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["image/jpeg", "image/pjpeg"]);
    }

    #[test]
    fn reordered_targets_share_registration_and_coalesce() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let entry = |target: &str, bytes: &[u8]| {
            neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new(target).unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(bytes),
                ),
            )
        };
        let first = Arc::new(
            SelectionOfferData::new(vec![
                entry("image/png", b"one"),
                entry("image/jpeg", b"two"),
            ])
            .unwrap(),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first.clone(),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        let reordered = Arc::new(
            SelectionOfferData::new(vec![
                entry("image/jpeg", b"two"),
                entry("image/png", b"new"),
            ])
            .unwrap(),
        );
        assert_eq!(
            native_registration_targets(&first),
            native_registration_targets(&reordered),
            "equivalent target sets must register in a stable order"
        );
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                reordered.clone(),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(1),
            ),
            StorePlan::CoalescedInPlace
        ));
        // Outside the coalescing window the same MIME vector is sent as a
        // fresh candidate, which Winit can adopt by ordered MIME equality.
        let mut fresh = WaylandSelectionState::<u64>::default();
        let first_again = Arc::new(
            SelectionOfferData::new(vec![
                entry("image/png", b"one"),
                entry("image/jpeg", b"two"),
            ])
            .unwrap(),
        );
        let payload = match fresh.prepare_store(
            WaylandSlot::Clipboard,
            first_again,
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        let first_again = Arc::new(
            SelectionOfferData::new(vec![
                entry("image/png", b"one"),
                entry("image/jpeg", b"two"),
            ])
            .unwrap(),
        );
        fresh.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first_again,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        let outside = match fresh.prepare_store(
            WaylandSlot::Clipboard,
            reordered,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected outside-window AnnounceNow, got {other:?}"),
        };
        assert_eq!(
            native_registration_targets(&outside.snapshot()),
            native_registration_targets(&first)
        );
    }

    #[test]
    fn rejected_replacement_detaches_source_and_keeps_local_offer() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let initial = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            initial.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            initial,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );

        let png = Arc::new(
            SelectionOfferData::new(vec![neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("image/png").unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(&b"\x89PNG"[..]),
                ),
            )])
            .unwrap(),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            png.clone(),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            png.clone(),
            payload,
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        );
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: Some(1),
            },
        );

        // The compositor kept source 1; source state is detached while local
        // reads keep the newest desired value.
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Owned(1))
                .map(|offer| offer.entries().to_vec()),
            Some(png.entries().to_vec()),
        );
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                png.clone(),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(2),
            ),
            StorePlan::AnnounceNow { .. }
        ));
    }

    #[test]
    fn settlement_events_are_scoped_to_matching_token_and_lost_foreign_clears_local() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let initial = offer("keep");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            initial.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            initial.clone(),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 9,
                surviving: None,
            },
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(9));
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                initial.clone(),
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(1),
            ),
            StorePlan::Unchanged
        ));

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                initial,
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(2),
            ),
            StorePlan::AnnounceNow { .. }
        ));
        assert!(matches!(
            state.local_offer(WaylandSlot::Clipboard, LiveOwnership::Foreign),
            None
        ));
        assert!(!state.has_local_offer(WaylandSlot::Clipboard));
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            bytes_offer,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("owned"),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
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
        assert!(!state.has_local_offer(WaylandSlot::Clipboard));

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

    #[test]
    fn confirmed_lost_event_reports_once_even_while_unfocused() {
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
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer("owned"),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));

        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("a confirmed Lost event is authoritative without focus");
        assert_eq!(lost.text_payload().as_deref(), Some("owned"));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "loss is reported once"
        );
        assert!(!state.has_local_offer(WaylandSlot::Clipboard));
    }

    #[test]
    fn lost_old_token_does_not_clear_same_mime_replacement() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let first = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first.clone(),
            payload,
            LiveOwnership::NotOwned,
            t0,
        );

        let replacement = offer("new");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            replacement.clone(),
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected replacement AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            replacement.clone(),
            payload,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        );

        // Winit reports a same-MIME replacement as Lost(old) then Accepted(new).
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(2));

        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Owned(2))
                .is_none(),
            "the replaced old token being lost is not a loss of the new source"
        );
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Owned(2))
                .and_then(|offer| offer.text_payload()),
            Some("new".to_owned())
        );
    }

    #[test]
    fn rejected_candidate_ignores_unrelated_lost_and_reports_surviving_token() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let initial = offer("seat-b");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            initial.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            initial,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(2));

        let candidate = Arc::new(
            SelectionOfferData::new(vec![neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("image/png").unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(&b"\x89PNG"[..]),
                ),
            )])
            .unwrap(),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            candidate.clone(),
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected candidate AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            3,
            candidate.clone(),
            payload,
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(1),
        );
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 3,
                surviving: Some(2),
            },
        );

        // A loss from another seat's retained source must not clear seat B's
        // desired local offer.
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "unrelated token loss must not clear a rejected-state offer"
        );
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .map(|offer| offer.entries().to_vec()),
            Some(candidate.entries().to_vec())
        );

        // The surviving source's own loss is still reported once.
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(2));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("surviving token loss must clear and report the slot");
        assert_eq!(lost.entries().to_vec(), candidate.entries().to_vec());
        assert!(!state.has_local_offer(WaylandSlot::Clipboard));
    }

    #[test]
    fn confirmed_survivor_from_focused_seat_overrides_slot_token() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let seat_b = offer("seat-b");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            seat_b.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            7,
            seat_b,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(7));

        let candidate = Arc::new(
            SelectionOfferData::new(vec![SelectionOfferEntry::new(
                SelectionTarget::new("image/png").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"png"[..])),
            )])
            .unwrap(),
        );
        // The focused seat reports survivor token 2 while the slot still
        // records seat B's token 7.
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            candidate.clone(),
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            3,
            candidate.clone(),
            payload,
            LiveOwnership::Owned(2),
            t0 + Duration::from_millis(1),
        );
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 3,
                surviving: Some(2),
            },
        );

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(7));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "seat B's token is not the survivor of seat A's rejected candidate"
        );
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .map(|offer| offer.entries().to_vec()),
            Some(candidate.entries().to_vec())
        );

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(2));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("the focused seat's confirmed survivor loss must report");
        assert_eq!(lost.entries().to_vec(), candidate.entries().to_vec());
    }

    #[test]
    fn undrained_rejected_candidate_does_not_become_survivor() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        let second = offer("second");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            second.clone(),
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected second AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            second,
            payload,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        );

        // Commit candidate 3 before candidate 2's Rejected event is drained.
        // Winit still reports the confirmed survivor token 1.
        let third = offer("third");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            third.clone(),
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(2),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected third AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            3,
            third.clone(),
            payload,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(2),
        );

        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: Some(1),
            },
        );
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 3,
                surviving: Some(1),
            },
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(2));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "the rejected candidate token must not become the survivor"
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("the confirmed survivor's loss must report");
        assert_eq!(lost.entries().to_vec(), third.entries().to_vec());
    }

    #[test]
    fn dirty_source_preserves_surviving_token_across_rejection() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let text = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            text.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            text,
            payload,
            LiveOwnership::Owned(1),
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        let png_offer = |bytes: &[u8]| {
            Arc::new(
                SelectionOfferData::new(vec![SelectionOfferEntry::new(
                    SelectionTarget::new("image/png").unwrap(),
                    None,
                    SelectionData::Bytes(SelectionBytes::new(bytes)),
                )])
                .unwrap(),
            )
        };
        let first_png = png_offer(b"one");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first_png.clone(),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected replacement AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            first_png,
            payload,
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        );

        let second_png = png_offer(b"two");
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                second_png.clone(),
                LiveOwnership::Owned(2),
                t0 + Duration::from_millis(2),
            ),
            StorePlan::CoalescedInPlace
        ));
        assert!(matches!(state.clipboard.source, SourceState::Dirty { .. }));
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: Some(1),
            },
        );

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(9));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "unrelated loss must not clear a Dirty->Rejected surviving token"
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("surviving token loss must report");
        assert_eq!(lost.entries().to_vec(), second_png.entries().to_vec());
    }

    #[test]
    fn rejected_deferred_store_reports_confirmed_survivor_loss() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        let deferred = offer("deferred");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            deferred.clone(),
            LiveOwnership::Unobservable,
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Clipboard, deferred, payload);
        let payload =
            match state.prepare_pending_flush(WaylandSlot::Clipboard, LiveOwnership::Owned(1)) {
                FlushPlan::Announce { payload, .. } => payload,
                other => panic!("expected pending Announce, got {other:?}"),
            };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            offer("deferred"),
            payload,
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(2),
        );
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: Some(1),
            },
        );

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(9));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "unrelated loss must not clear the deferred store"
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("the confirmed survivor loss must report the deferred offer");
        assert_eq!(lost.text_payload().as_deref(), Some("deferred"));
    }

    #[test]
    fn newer_store_survives_unreported_lost_event() {
        let t0 = Instant::now();
        let mut state = WaylandSelectionState::<u64>::default();
        let first = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));

        let newer = offer("newer");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            newer.clone(),
            LiveOwnership::Unobservable,
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected newer AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            newer,
            payload,
            LiveOwnership::Unobservable,
            t0 + Duration::from_millis(1),
        );

        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "an older token's loss must not clear a newer store"
        );
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .and_then(|offer| offer.text_payload()),
            Some("newer".to_owned())
        );
    }

    #[test]
    fn pending_store_superseded_by_foreign_owner_announces_new_offer() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let old = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Primary,
            old.clone(),
            LiveOwnership::Unobservable,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.defer_unfocused(WaylandSlot::Primary, old, payload);

        let new = offer("new");
        let payload = match state.prepare_store(
            WaylandSlot::Primary,
            new,
            LiveOwnership::Foreign,
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected fresh AnnounceNow, got {other:?}"),
        };
        assert_eq!(payload.snapshot().text_payload().as_deref(), Some("new"));
        assert!(matches!(
            state.prepare_pending_flush(WaylandSlot::Primary, LiveOwnership::NotOwned),
            FlushPlan::None
        ));
        assert!(!state.has_pending(WaylandSlot::Primary));
    }

    #[test]
    fn html_charset_offer_also_advertises_plain_html_target() {
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionOfferEntry, SelectionTarget,
        };
        let html = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("text/html;charset=utf-8").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(&b"<p>x</p>"[..])),
        )])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&html)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["text/html;charset=utf-8", "text/html"]);

        let both = SelectionOfferData::new(vec![
            SelectionOfferEntry::new(
                SelectionTarget::new("text/html;charset=utf-8").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"<p>utf8</p>"[..])),
            ),
            SelectionOfferEntry::new(
                SelectionTarget::new("text/html").unwrap(),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"<p>plain</p>"[..])),
            ),
        ])
        .unwrap();
        let names: Vec<String> = native_registration_targets(&both)
            .into_iter()
            .map(|target| target.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["text/html;charset=utf-8", "text/html"]);
    }

    #[test]
    fn failed_announcement_keeps_previous_local_offer() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                offer("unannounced"),
                LiveOwnership::NotOwned,
                t0,
            ),
            StorePlan::AnnounceNow { .. }
        ));
        assert_eq!(
            state.local_offer(WaylandSlot::Clipboard, LiveOwnership::Owned(1)),
            None,
            "a failed set_selection must not leave the new offer locally owned"
        );

        let initial = offer("old");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            initial.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            initial,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        let next = offer("new");
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                next,
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(200),
            ),
            StorePlan::AnnounceNow { .. }
        ));
        assert_eq!(
            state
                .local_offer(WaylandSlot::Clipboard, LiveOwnership::Owned(1))
                .and_then(|offer| offer.text_payload()),
            Some("old".to_owned())
        );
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
    fn seat_removal_while_replacement_pending_reports_confirmed_loss_once() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        let replacement = offer("replacement");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            replacement.clone(),
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected replacement AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            replacement,
            payload,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        );

        // Seat removal emits Rejected(B, None) then Lost(A).
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: None,
            },
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));

        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("confirmed predecessor loss must be reported once");
        assert_eq!(lost.text_payload().as_deref(), Some("replacement"));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "loss must be reported once"
        );
    }

    #[test]
    fn unconfirmed_predecessor_accepted_then_seat_removed_reports_loss_once() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let first = offer("first");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );

        let second = offer("second");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            second.clone(),
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected second AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            second,
            payload,
            LiveOwnership::Owned(1),
            t0 + REANNOUNCE_COALESCE_WINDOW + Duration::from_millis(1),
        );

        // Predecessor 1 is accepted in Winit before seat removal clears both.
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: None,
            },
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));

        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("confirmed predecessor loss must report after seat removal");
        assert_eq!(lost.text_payload().as_deref(), Some("second"));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none()
        );
    }

    #[test]
    fn multi_seat_pending_replacement_does_not_conflate_other_seat_confirmed_token() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let seat_a = offer("seat-a");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            seat_a.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            seat_a,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        // Focus moved to seat B, which holds its own unconfirmed token 7.
        let seat_b = offer("seat-b");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            seat_b.clone(),
            LiveOwnership::Owned(7),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected seat-b AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            seat_b,
            payload,
            LiveOwnership::Owned(7),
            t0 + Duration::from_millis(1),
        );

        // Seat B's candidate is rejected without a survivor and token 7 was
        // never confirmed (no Lost(7)): must not falsely report seat A's loss.
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: None,
            },
        );
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none(),
            "seat A's confirmed token must not cause a false loss on seat B"
        );
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::NotOwned)
                .is_none(),
            "unconfirmed predecessor on seat B must not report loss on NotOwned"
        );
    }

    #[test]
    fn multi_seat_confirmed_predecessor_loss_reports_after_rejection() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let seat_a = offer("seat-a");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            seat_a.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            seat_a,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        // Focus returns to seat B, whose confirmed token 7 was established
        // earlier before seat A became the slot's active token.
        let seat_b = offer("seat-b");
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            seat_b.clone(),
            LiveOwnership::Owned(7),
            t0 + Duration::from_millis(1),
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected seat-b AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            seat_b,
            payload,
            LiveOwnership::Owned(7),
            t0 + Duration::from_millis(1),
        );

        // Seat B is removed: Winit emits Rejected(2, None) then Lost(7).
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: None,
            },
        );
        // Unrelated loss on seat A must not trigger seat B's watcher.
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none()
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(7));
        let lost = state
            .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
            .expect("confirmed predecessor 7's loss on seat B must report once");
        assert_eq!(lost.text_payload().as_deref(), Some("seat-b"));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_none()
        );
    }

    #[test]
    fn live_generation_tracks_latest_offer_across_rejection_and_clears_on_loss() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = Instant::now();
        let live_gen = state.live_generation(WaylandSlot::Clipboard);
        assert_eq!(live_gen.current(), SelectionGeneration::UNSPECIFIED);

        let g1 = SelectionGeneration::new(10);
        let g2 = SelectionGeneration::new(11);
        let first = Arc::new(
            SelectionOfferData::text("first")
                .unwrap()
                .with_generation(g1),
        );
        let payload = match state.prepare_store(
            WaylandSlot::Clipboard,
            first.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            first,
            payload,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));
        assert_eq!(live_gen.current(), g1);

        // Identical content with a newer generation updates live_generation.
        let same_newer = Arc::new(
            SelectionOfferData::text("first")
                .unwrap()
                .with_generation(g2),
        );
        assert!(matches!(
            state.prepare_store(
                WaylandSlot::Clipboard,
                same_newer,
                LiveOwnership::Owned(1),
                t0 + Duration::from_millis(1),
            ),
            StorePlan::Unchanged
        ));
        assert_eq!(live_gen.current(), g2);

        state.process_event(WaylandSlot::Clipboard, SlotEvent::Lost(1));
        assert!(
            state
                .take_lost_offer(WaylandSlot::Clipboard, LiveOwnership::Unobservable)
                .is_some()
        );
        assert_eq!(live_gen.current(), SelectionGeneration::UNSPECIFIED);
    }
}
