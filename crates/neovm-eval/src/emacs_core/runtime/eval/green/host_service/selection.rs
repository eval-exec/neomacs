use crate::emacs_core::eval::protocol::DisplayHost;
use crate::host_effect::contracts::OwnedNativeData;
use crate::host_effect::native_outcome::{NativeOutcome, NativeReply};
use crate::host_effect::selection::{
    SelectionHostReply as SelectionReply, SelectionOwnerReply, SelectionQueryHostReply,
    SelectionRequest, offer_to_protocol, selection_name_to_protocol, selection_query_to_protocol,
    value_reply,
};
use neomacs_display_protocol::{
    SelectionError, SelectionExistence, SelectionOwner, SelectionReply as ProtocolReply,
};

pub(super) fn perform_selection(
    host: &mut dyn DisplayHost,
    request: SelectionRequest,
) -> NativeOutcome {
    let reply: Result<SelectionReply, String> = match request {
        SelectionRequest::ClipboardSet(text) => host
            .set_clipboard_text(text.as_deref())
            .map(|()| SelectionReply::Set),
        SelectionRequest::ClipboardGet => host
            .clipboard_text()
            .map(|value| SelectionReply::Clipboard(value.map(value_reply))),
        SelectionRequest::PrimarySet(text) => host
            .set_primary_selection_text(text.as_deref())
            .map(|()| SelectionReply::Set),
        SelectionRequest::PrimaryGet => host
            .primary_selection_text()
            .map(|value| SelectionReply::Primary(value.map(value_reply))),
        SelectionRequest::PrimaryOwner => host
            .primary_selection_owner()
            .map(|owner| SelectionReply::Owner(owner_reply(owner))),
        SelectionRequest::SelectionGet { selection, query } => {
            (|| -> Result<SelectionReply, SelectionError> {
                let selection = selection_name_to_protocol(selection)?;
                let request = selection_query_to_protocol(query)?;
                host.selection_get(selection, request)
                    .map(|reply| SelectionReply::Selection(reply_to_contract(reply)))
            })()
            .map_err(|err| err.to_string())
        }
        SelectionRequest::SelectionSet { selection, offer } => {
            (|| -> Result<SelectionReply, SelectionError> {
                let selection = selection_name_to_protocol(selection)?;
                let offer = offer
                    .map(offer_to_protocol)
                    .transpose()?
                    .map(std::sync::Arc::new);
                host.selection_set(selection, offer)
                    .map(|()| SelectionReply::Set)
            })()
            .map_err(|err| err.to_string())
        }
        SelectionRequest::SelectionExists { selection } => {
            (|| -> Result<SelectionReply, SelectionError> {
                let selection = selection_name_to_protocol(selection)?;
                host.selection_exists(selection).map(|existence| {
                    SelectionReply::Exists(matches!(existence, SelectionExistence::Present))
                })
            })()
            .map_err(|err| err.to_string())
        }
        SelectionRequest::SelectionOwner { selection } => {
            (|| -> Result<SelectionReply, SelectionError> {
                let selection = selection_name_to_protocol(selection)?;
                host.selection_owner(selection)
                    .map(|owner| SelectionReply::Owner(owner_reply(owner)))
            })()
            .map_err(|err| err.to_string())
        }
    };
    match reply {
        Ok(reply) => NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
            reply,
        ))),
        Err(message) => NativeOutcome::Reply(NativeReply::LispError(
            OwnedNativeData::SelectionReply(SelectionReply::HostError(message)),
        )),
    }
}

fn reply_to_contract(reply: ProtocolReply) -> SelectionQueryHostReply {
    match reply {
        ProtocolReply::Targets(targets) => SelectionQueryHostReply::Targets(
            targets
                .into_vec()
                .into_iter()
                .map(|target| target.as_str().to_owned())
                .collect(),
        ),
        ProtocolReply::Data(value) => SelectionQueryHostReply::Data(value_reply(value)),
        ProtocolReply::Absent(_) => SelectionQueryHostReply::Absent,
    }
}

fn owner_reply(owner: SelectionOwner) -> SelectionOwnerReply {
    match owner {
        SelectionOwner::ThisProcess => SelectionOwnerReply::ThisProcess,
        SelectionOwner::OtherProcess => SelectionOwnerReply::OtherProcess,
        SelectionOwner::None => SelectionOwnerReply::None,
        SelectionOwner::Unknown => SelectionOwnerReply::Unknown,
    }
}
