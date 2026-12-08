use neovm_core::host_effect::encoded::SharedHandlePayload;
use std::rc::Rc;

enum BadRcMarker {}
enum BadValueMarker {}

impl SharedHandlePayload for BadRcMarker {
    type Value = Rc<()>;
}

impl SharedHandlePayload for BadValueMarker {
    type Value = neovm_core::Value;
}

fn main() {}
