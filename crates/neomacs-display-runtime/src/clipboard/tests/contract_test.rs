//! The contract every [`ClipboardBackend`] satisfies.

use super::*;
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionError, SelectionExistence, SelectionOfferData,
    SelectionReply, SelectionRequest, SelectionTarget, SelectionValue, TargetList,
};

#[derive(Default)]
struct FakeBackend {
    selections: std::collections::HashMap<ClipboardSelection, std::sync::Arc<SelectionOfferData>>,
}

fn text_offer(text: &str) -> std::sync::Arc<SelectionOfferData> {
    std::sync::Arc::new(SelectionOfferData::text(text).expect("text offer"))
}

fn get_text() -> SelectionRequest {
    SelectionRequest::Target(SelectionTarget::from_known(KnownTarget::Utf8String))
}

fn entry_reply(offer: &SelectionOfferData, request: &SelectionRequest) -> SelectionReply {
    match request {
        SelectionRequest::Targets => SelectionReply::Targets(TargetList::new(
            offer
                .entries()
                .iter()
                .map(|entry| entry.advertised().clone()),
        )),
        SelectionRequest::Timestamp => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        SelectionRequest::Target(target) => match offer.entry_for(target) {
            Some(entry) => {
                SelectionReply::Data(local_value_from_entry(entry, offer.decoded_text()))
            }
            None => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        },
    }
}

impl ClipboardBackend for FakeBackend {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        self.selections
            .insert(selection.clone(), std::sync::Arc::new(offer.clone()));
        Ok(())
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        self.selections.remove(selection);
        Ok(())
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Ok(match self.selections.get(selection) {
            Some(offer) => entry_reply(offer, request),
            None => SelectionReply::Absent(SelectionAbsence::NoSelection),
        })
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(if self.selections.contains_key(selection) {
            SelectionExistence::Present
        } else {
            SelectionExistence::Absent
        })
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(if self.selections.contains_key(selection) {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::None
        })
    }
}

struct LyingBackend;

impl ClipboardBackend for LyingBackend {
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        _offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        _request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Err(SelectionError::Transport {
            operation: SelectionOperation::Get,
            detail: "selection is empty".to_owned(),
        })
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Unknown)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(SelectionOwner::Unknown)
    }
}

struct AliasingBackend {
    value: std::sync::Arc<SelectionOfferData>,
}

impl Default for AliasingBackend {
    fn default() -> Self {
        Self {
            value: text_offer(""),
        }
    }
}

impl ClipboardBackend for AliasingBackend {
    fn set(
        &mut self,
        _selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        self.value = std::sync::Arc::new(offer.clone());
        Ok(())
    }

    fn clear(&mut self, _selection: &ClipboardSelection) -> Result<(), SelectionError> {
        self.value = text_offer("");
        Ok(())
    }

    fn get(
        &mut self,
        _selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Ok(entry_reply(&self.value, request))
    }

    fn existence(
        &mut self,
        _selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        Ok(SelectionExistence::Present)
    }

    fn owner(&mut self, _selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        Ok(SelectionOwner::Unknown)
    }
}

fn read_text(
    backend: &mut dyn ClipboardBackend,
    selection: &ClipboardSelection,
) -> Result<SelectionReply, SelectionError> {
    backend.get(selection, &get_text())
}

fn assert_contract(backend: &mut dyn ClipboardBackend) {
    const PROBE: &str = "neomacs clipboard contract probe 3f8a2c";
    let clipboard = ClipboardSelection::Clipboard;
    let primary = ClipboardSelection::Primary;

    read_text(backend, &clipboard).expect("absence must be an answer, not a transport error");

    for sample in [PROBE, "#include <stdlib.h>\r\n", "A\rB\n\rC\r\n\r\nD"] {
        backend
            .set(&clipboard, &text_offer(sample))
            .expect("setting text must not fail");
        assert_eq!(
            read_text(backend, &clipboard).expect("reading text must not fail"),
            SelectionReply::Data(SelectionValue::decoded(sample)),
            "a backend must read back {sample:?} verbatim without stripping CR"
        );
    }

    backend
        .set(&clipboard, &text_offer(""))
        .expect("setting empty text must not fail");
    assert_eq!(
        read_text(backend, &clipboard).expect("reading text must not fail"),
        SelectionReply::Data(SelectionValue::decoded("")),
        "an empty selection is text, not absence"
    );

    backend
        .set(&clipboard, &text_offer(PROBE))
        .expect("setting text must not fail");
    assert_ne!(
        read_text(backend, &primary).expect("reading PRIMARY must not fail"),
        SelectionReply::Data(SelectionValue::decoded(PROBE)),
        "PRIMARY must not alias CLIPBOARD"
    );

    backend.clear(&clipboard).expect("clearing must not fail");
    let cleared =
        read_text(backend, &clipboard).expect("absence must be an answer, not a transport error");
    assert_ne!(
        cleared,
        SelectionReply::Data(SelectionValue::decoded("")),
        "a cleared selection must not read as empty text"
    );
}

#[test]
fn the_fake_backend_satisfies_the_text_contract() {
    assert_contract(&mut FakeBackend::default());
}

#[test]
#[should_panic(expected = "absence must be an answer")]
fn a_backend_that_reports_absence_as_an_error_fails_the_contract() {
    assert_contract(&mut LyingBackend);
}

#[test]
#[should_panic(expected = "PRIMARY must not alias CLIPBOARD")]
fn a_backend_that_aliases_the_selections_fails_the_contract() {
    assert_contract(&mut AliasingBackend::default());
}

#[test]
fn live_backend_satisfies_the_text_contract() {
    if std::env::var_os("NEOMACS_CLIPBOARD_LIVE_TEST").is_none() {
        return;
    }
    let mut backend =
        platform::live_backend_for_contract_test().expect("system clipboard backend should open");
    assert_contract(&mut backend);
}
