//! Typed native payloads for the selection primitives.
//!
//! A selection call is evaluated by its calling Lisp thread: arity,
//! argument conversion and the Lisp result are decided there, exactly as GNU
//! runs the call on the thread that made it. Only these owned values cross to
//! the owner that holds the display host; no `Value`, root or evaluator
//! borrow crosses. The reply is a value or a host error; a transport failure
//! is not represented here.
//!
//! The types are defined in [`super::contracts`] so the path-included
//! host-effect compile fixtures can name them; this module is the stable
//! production import path.

pub use super::contracts::{
    ForeignSelectionEncodingReply, SelectionDataReply, SelectionHostReply,
    SelectionHostReply as SelectionReply, SelectionNameReply, SelectionOfferEntryReply,
    SelectionOfferReply, SelectionOwnerReply, SelectionQueryHostReply, SelectionQueryReply,
    SelectionRequest, SelectionValueReply,
};

use neomacs_display_protocol::{
    AtomName, ForeignSelectionEncoding, SelectionData, SelectionError, SelectionGeneration,
    SelectionName, SelectionOfferData, SelectionOfferEntry, SelectionRequest as ProtocolRequest,
    SelectionTarget, SelectionValue,
};

pub(crate) fn selection_name_to_protocol(
    name: SelectionNameReply,
) -> Result<SelectionName, SelectionError> {
    match name {
        SelectionNameReply::Primary => Ok(SelectionName::primary()),
        SelectionNameReply::Clipboard => Ok(SelectionName::clipboard()),
        SelectionNameReply::Secondary => Ok(SelectionName::secondary()),
        SelectionNameReply::Named(name) => {
            SelectionName::from_symbol_name(&name).map_err(SelectionError::InvalidName)
        }
    }
}

pub(crate) fn selection_query_to_protocol(
    query: SelectionQueryReply,
) -> Result<ProtocolRequest, SelectionError> {
    match query {
        SelectionQueryReply::Targets => Ok(ProtocolRequest::Targets),
        SelectionQueryReply::Timestamp => Ok(ProtocolRequest::Timestamp),
        SelectionQueryReply::Target(name) => SelectionTarget::new(&name)
            .map(ProtocolRequest::from_target)
            .map_err(SelectionError::InvalidName),
    }
}

fn data_reply_to_protocol(data: SelectionDataReply) -> Result<SelectionData, SelectionError> {
    Ok(match data {
        SelectionDataReply::Bytes(bytes) => {
            SelectionData::Bytes(neomacs_display_protocol::SelectionBytes::from_vec(bytes))
        }
        SelectionDataReply::Atom(atom) => {
            SelectionData::Atom(AtomName::new(atom).map_err(SelectionError::InvalidName)?)
        }
        SelectionDataReply::Atoms(atoms) => SelectionData::Atoms(
            atoms
                .into_iter()
                .map(|atom| AtomName::new(atom).map_err(SelectionError::InvalidName))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        SelectionDataReply::Int16(value) => SelectionData::Int16(value),
        SelectionDataReply::UInt16(value) => SelectionData::UInt16(value),
        SelectionDataReply::Int16List(values) => SelectionData::Int16List(values),
        SelectionDataReply::UInt16List(values) => SelectionData::UInt16List(values),
        SelectionDataReply::Int32(value) => SelectionData::Int32(value),
        SelectionDataReply::UInt32(value) => SelectionData::UInt32(value),
        SelectionDataReply::Int32List(values) => SelectionData::Int32List(values),
        SelectionDataReply::UInt32List(values) => SelectionData::UInt32List(values),
        SelectionDataReply::Null => SelectionData::Null,
    })
}

fn data_to_reply(data: SelectionData) -> SelectionDataReply {
    match data {
        SelectionData::Bytes(bytes) => SelectionDataReply::Bytes(bytes.as_slice().to_vec()),
        SelectionData::Atom(atom) => SelectionDataReply::Atom(atom.into_arc().to_string()),
        SelectionData::Atoms(atoms) => SelectionDataReply::Atoms(
            atoms
                .into_iter()
                .map(|atom| atom.into_arc().to_string())
                .collect(),
        ),
        SelectionData::Int16(value) => SelectionDataReply::Int16(value),
        SelectionData::UInt16(value) => SelectionDataReply::UInt16(value),
        SelectionData::Int16List(values) => SelectionDataReply::Int16List(values),
        SelectionData::UInt16List(values) => SelectionDataReply::UInt16List(values),
        SelectionData::Int32(value) => SelectionDataReply::Int32(value),
        SelectionData::UInt32(value) => SelectionDataReply::UInt32(value),
        SelectionData::Int32List(values) => SelectionDataReply::Int32List(values),
        SelectionData::UInt32List(values) => SelectionDataReply::UInt32List(values),
        SelectionData::Null => SelectionDataReply::Null,
    }
}

fn encoding_to_reply(encoding: ForeignSelectionEncoding) -> ForeignSelectionEncodingReply {
    match encoding {
        ForeignSelectionEncoding::Utf8 => ForeignSelectionEncodingReply::Utf8,
        ForeignSelectionEncoding::CompoundText => ForeignSelectionEncodingReply::CompoundText,
        ForeignSelectionEncoding::String => ForeignSelectionEncodingReply::String,
    }
}

pub(crate) fn encoding_from_reply(
    encoding: ForeignSelectionEncodingReply,
) -> ForeignSelectionEncoding {
    match encoding {
        ForeignSelectionEncodingReply::Utf8 => ForeignSelectionEncoding::Utf8,
        ForeignSelectionEncodingReply::CompoundText => ForeignSelectionEncoding::CompoundText,
        ForeignSelectionEncodingReply::String => ForeignSelectionEncoding::String,
    }
}

pub(crate) fn value_reply(value: SelectionValue) -> SelectionValueReply {
    match value {
        SelectionValue::Decoded(text) => SelectionValueReply::Decoded(text),
        SelectionValue::Data(data) => SelectionValueReply::LocalData(data_to_reply(data)),
        SelectionValue::Foreign { data, encoding } => match data {
            SelectionData::Bytes(bytes) => SelectionValueReply::ForeignBytes {
                bytes: bytes.as_slice().to_vec(),
                encoding: encoding_to_reply(encoding),
            },
            data => SelectionValueReply::ForeignData {
                data: data_to_reply(data),
                encoding: encoding_to_reply(encoding),
            },
        },
    }
}

pub(crate) fn value_reply_to_protocol(
    value: SelectionValueReply,
) -> Result<SelectionValue, SelectionError> {
    Ok(match value {
        SelectionValueReply::Decoded(text) => SelectionValue::Decoded(text),
        SelectionValueReply::ForeignBytes { bytes, encoding } => SelectionValue::Foreign {
            data: SelectionData::Bytes(neomacs_display_protocol::SelectionBytes::from_vec(bytes)),
            encoding: encoding_from_reply(encoding),
        },
        SelectionValueReply::LocalData(data) => SelectionValue::Data(data_reply_to_protocol(data)?),
        SelectionValueReply::ForeignData { data, encoding } => SelectionValue::Foreign {
            data: data_reply_to_protocol(data)?,
            encoding: encoding_from_reply(encoding),
        },
    })
}

pub(crate) fn offer_to_protocol(
    offer: SelectionOfferReply,
) -> Result<SelectionOfferData, SelectionError> {
    let mut entries = Vec::with_capacity(offer.entries.len());
    for entry in offer.entries {
        let SelectionOfferEntryReply {
            advertised,
            wire_type,
            data,
        } = entry;
        let advertised = SelectionTarget::new(&advertised).map_err(SelectionError::InvalidName)?;
        let wire_type = wire_type
            .map(|name| AtomName::new(name).map_err(SelectionError::InvalidName))
            .transpose()?;
        entries.push(SelectionOfferEntry::new(
            advertised,
            wire_type,
            data_reply_to_protocol(data)?,
        ));
    }
    SelectionOfferData::new_with_decoded_text(entries, offer.decoded_text).map(|data| {
        data.with_request_time(offer.request_time)
            .with_generation(SelectionGeneration::new(offer.generation))
    })
}
