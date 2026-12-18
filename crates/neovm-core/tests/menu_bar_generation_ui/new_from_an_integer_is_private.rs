//! GH #983: a generation cannot be built from an integer outside the protocol
//! crate. Only the evaluator's dispatch table mints live ones; a hand-made
//! number could pass a stale snapshot off as the newest.
use neomacs_display_protocol::menu::MenuBarGeneration;

fn main() {
    let forged = MenuBarGeneration::new(5);
    let _ = forged.get();
}
