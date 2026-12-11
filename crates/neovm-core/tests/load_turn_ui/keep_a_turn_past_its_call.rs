use neovm_core::emacs_core::eval::Context;
use neovm_core::load_turn_contract::{with_load_turn, LoadTurn};

fn keep(ctx: &mut Context) -> LoadTurn<'static> {
    with_load_turn(ctx, |_, turn| turn)
}

fn main() {
    let _ = keep;
}
