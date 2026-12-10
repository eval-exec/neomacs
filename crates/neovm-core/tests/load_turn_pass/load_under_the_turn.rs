use neovm_core::emacs_core::eval::Context;
use neovm_core::load_turn_contract::{load_in_turn, with_load_turn};
use std::path::Path;

// The token is `Copy` inside its turn, and a nested turn may be minted
// while an outer one is live (a `require` inside a loaded file).
fn load_twice(ctx: &mut Context, path: &Path) {
    let _ = with_load_turn(ctx, |ctx, turn| {
        let _ = load_in_turn(ctx, turn, path);
        let _ = with_load_turn(ctx, |ctx, inner| load_in_turn(ctx, inner, path));
        load_in_turn(ctx, turn, path)
    });
}

fn main() {
    let _ = load_twice;
}
