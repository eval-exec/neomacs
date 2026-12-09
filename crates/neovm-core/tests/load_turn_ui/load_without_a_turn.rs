use neovm_core::emacs_core::eval::Context;
use neovm_core::load_turn_contract::load_in_turn;
use std::path::Path;

fn load(ctx: &mut Context, path: &Path) {
    let _ = load_in_turn(ctx, path);
}

fn main() {
    let _ = load;
}
