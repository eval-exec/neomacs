//! Process-local stand-in for selections that a platform clipboard backend
//! does not expose natively, plus shared target/value conversion helpers.

use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionData, SelectionExistence, SelectionName,
    SelectionOfferData, SelectionOfferEntry, SelectionOwner, SelectionReply, SelectionRequest,
    SelectionTarget, SelectionValue, TargetList,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Process-local stand-in for a single selection slot that the platform
/// clipboard does not expose. Keeps the full offered target set, not just text.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum PrivateSelection {
    /// Nobody owns the selection.
    #[default]
    Vacant,
    /// This process owns the selection with `offer`.
    Owned(Arc<SelectionOfferData>),
}

impl PrivateSelection {
    pub(crate) fn store(&mut self, offer: Option<Arc<SelectionOfferData>>) {
        *self = match offer {
            Some(offer) => Self::Owned(offer),
            None => Self::Vacant,
        };
    }

    pub(crate) fn reply(&self, request: &SelectionRequest) -> SelectionReply {
        let Self::Owned(offer) = self else {
            return SelectionReply::Absent(SelectionAbsence::NoSelection);
        };
        match request {
            SelectionRequest::Targets => SelectionReply::Targets(TargetList::new(
                offer
                    .entries()
                    .iter()
                    .map(|entry| entry.advertised().clone()),
            )),
            SelectionRequest::Timestamp => {
                SelectionReply::Absent(SelectionAbsence::TargetUnavailable)
            }
            SelectionRequest::Target(target) => match offer.entry_for(target) {
                Some(entry) => {
                    SelectionReply::Data(local_value_from_entry(entry, offer.decoded_text()))
                }
                None => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
            },
        }
    }

    pub(crate) fn existence(&self) -> SelectionExistence {
        match self {
            Self::Owned(_) => SelectionExistence::Present,
            Self::Vacant => SelectionExistence::Absent,
        }
    }

    pub(crate) fn owner(&self) -> SelectionOwner {
        match self {
            Self::Owned(_) => SelectionOwner::ThisProcess,
            Self::Vacant => SelectionOwner::None,
        }
    }
}

/// Process-local selection store keyed by [`SelectionName`] for selections that
/// the active platform backend does not expose natively (such as `SECONDARY`
/// and custom named selections on Wayland, Windows, and fallback backends, or
/// `PRIMARY` when a Wayland compositor lacks `zwp_primary_selection_v1`).
///
/// Mirrors GNU Emacs's process-local selection semantics (`LOCAL_SELECTION` in
/// `src/pgtkselect.c` with GTK3's Wayland local selection store, and
/// `w32-win.el`'s `'x-selections` on Windows): each selection retains its full
/// multi-target offer, exact `ThisProcess`/`None` ownership, and
/// `Present`/`Absent` existence without aliasing `CLIPBOARD` or failing with
/// `Unsupported`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PrivateSelectionStore {
    slots: HashMap<SelectionName, PrivateSelection>,
}

impl PrivateSelectionStore {
    pub(crate) fn store(
        &mut self,
        selection: &SelectionName,
        offer: Option<Arc<SelectionOfferData>>,
    ) {
        match offer {
            Some(offer) => {
                self.slots
                    .entry(selection.clone())
                    .or_default()
                    .store(Some(offer));
            }
            None => {
                self.slots.remove(selection);
            }
        }
    }

    pub(crate) fn reply(
        &self,
        selection: &SelectionName,
        request: &SelectionRequest,
    ) -> SelectionReply {
        match self.slots.get(selection) {
            Some(slot) => slot.reply(request),
            None => SelectionReply::Absent(SelectionAbsence::NoSelection),
        }
    }

    pub(crate) fn existence(&self, selection: &SelectionName) -> SelectionExistence {
        match self.slots.get(selection) {
            Some(slot) => slot.existence(),
            None => SelectionExistence::Absent,
        }
    }

    pub(crate) fn owner(&self, selection: &SelectionName) -> SelectionOwner {
        match self.slots.get(selection) {
            Some(slot) => slot.owner(),
            None => SelectionOwner::None,
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
#[allow(dead_code)]
pub(super) fn is_text_target(target: &SelectionTarget) -> bool {
    matches!(
        target.known(),
        Some(
            KnownTarget::String
                | KnownTarget::Utf8String
                | KnownTarget::Text
                | KnownTarget::CompoundText
                | KnownTarget::TextPlain
                | KnownTarget::TextPlainUtf8
                | KnownTarget::CString
        )
    )
}

pub(crate) fn local_value_from_entry(
    entry: &SelectionOfferEntry,
    decoded_text: Option<&str>,
) -> SelectionValue {
    if let Some(text) = decoded_text
        && matches!(entry.data(), SelectionData::Bytes(_))
        && is_text_target(entry.advertised())
    {
        return SelectionValue::Decoded(text.to_owned());
    }
    SelectionValue::Data(entry.data().clone())
}
