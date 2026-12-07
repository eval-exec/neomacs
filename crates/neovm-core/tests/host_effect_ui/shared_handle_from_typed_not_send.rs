//! `SharedHandle::from_typed` itself must enforce `Send + Sync` (and `Eq`),
//! independent of `SharedHandlePayload::Value`.
#[path = "../../../neovm-eval/src/host_effect/contracts.rs"]
mod contracts;

use std::rc::Rc;

fn main() {
    let _rc = contracts::SharedHandle::<contracts::GraphicalDisplayIdentityPayload>::from_typed(
        Rc::new(()),
    );
    let _val = contracts::SharedHandle::<contracts::GraphicalDisplayIdentityPayload>::from_typed(
        neovm_core::Value::NIL,
    );
}
