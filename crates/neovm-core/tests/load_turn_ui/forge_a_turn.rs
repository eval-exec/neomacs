use neovm_core::emacs_core::eval::Context;
use neovm_core::load_turn_contract::{load_in_turn, LoadTurn};
use std::marker::PhantomData;
use std::path::Path;

fn load(ctx: &mut Context, path: &Path) {
    let forged = LoadTurn {
        _brand: PhantomData,
        _not_send: PhantomData,
    };
    let _ = load_in_turn(ctx, forged, path);
}

fn main() {
    let _ = load;
}
