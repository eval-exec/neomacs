use neovm_eval::emacs_core::eval::Context;
use neovm_eval::owner_escape_contract::parallel_park_in_turn_contract;

// `Context::parallel_park_in_turn` requires `H: EscapeRoots + ?Sized` so no
// Rust-local `Value` can cross a parallel park unrooted (`PARALLEL-IN-HOSTED-r6` §2.2).
struct UnrootedParkLocal;

fn bad_park(ctx: &mut Context, local: &UnrootedParkLocal) {
    parallel_park_in_turn_contract(ctx, local);
}

fn main() {
    let _ = bad_park;
}
