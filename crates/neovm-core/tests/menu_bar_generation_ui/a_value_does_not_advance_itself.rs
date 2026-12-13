//! GH #983: a consumer that holds a generation (an AppKit item stamp, an input
//! event) must not be able to name the next one: minting belongs to the
//! evaluator's dispatch table alone.
use neomacs_display_protocol::menu::MenuBarGeneration;

fn main() {
    let newer = MenuBarGeneration::ZERO.next();
    let _ = newer.get();
}
