//! GH #983: the generation's field is private, so the struct literal is not a
//! way around the producer either.
use neomacs_display_protocol::menu::MenuBarGeneration;

fn main() {
    let forged = MenuBarGeneration(5);
    let _ = forged.get();
}
