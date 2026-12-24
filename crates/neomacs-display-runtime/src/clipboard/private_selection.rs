//! Process-local stand-in for selections that a platform clipboard backend
//! does not expose natively, plus shared target/value conversion helpers.

use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionCapability, SelectionData, SelectionError,
    SelectionExistence, SelectionOfferData, SelectionOfferEntry, SelectionOwner, SelectionReply,
    SelectionRequest, SelectionTarget, SelectionValue, TargetList,
};
use std::sync::Arc;

/// Process-local stand-in for a selection the platform clipboard does not
/// expose. Keeps the full offered target set, not just text.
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

pub(super) fn selection_unsupported() -> SelectionError {
    SelectionError::Unsupported(SelectionCapability::NamedSelections)
}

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
