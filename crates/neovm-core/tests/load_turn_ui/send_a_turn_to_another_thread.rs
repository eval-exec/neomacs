use neovm_core::emacs_core::eval::Context;
use neovm_core::load_turn_contract::with_load_turn;

// A scoped thread needs `Send` but not `'static`, so the only failure is the
// token's thread confinement.
fn send(ctx: &mut Context) {
    with_load_turn(ctx, |_, turn| {
        std::thread::scope(|scope| {
            scope.spawn(move || drop(turn));
        });
    });
}

fn main() {
    let _ = send;
}
