use neovm_eval::emacs_core::eval::Context;

// `Context::routed_host_hop` requires `H: EscapeRoots + ?Sized` so no Rust-local
// `Value` can cross a host-service park unrooted (`PARALLEL-IN-HOSTED-r6` §2.2).
struct UnrootedHostHopLocal;

fn bad_hop(ctx: &mut Context, local: &UnrootedHostHopLocal) {
    let _ = ctx.routed_host_hop(local, |_| Ok(()));
}

fn main() {
    let _ = bad_hop;
}
