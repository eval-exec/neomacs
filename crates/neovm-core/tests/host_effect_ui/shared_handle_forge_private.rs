use neovm_core::host_effect::contracts::{GraphicalDisplayIdentityPayload, SharedHandle};

fn main() {
    let _forged = SharedHandle::<GraphicalDisplayIdentityPayload>::from_typed(42_u64);
}
