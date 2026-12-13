//! GH #983: a consumer of native menu-bar snapshots carries a
//! `MenuBarGeneration`: it orders snapshots by it and reads the number for
//! logs. It never makes one.
use neomacs_display_protocol::menu::MenuBarGeneration;

fn newest(first: MenuBarGeneration, second: MenuBarGeneration) -> MenuBarGeneration {
    if first < second { second } else { first }
}

fn main() {
    let none = MenuBarGeneration::ZERO;
    assert!(none.is_zero());
    assert_eq!(none.get(), 0);
    assert_eq!(newest(none, none), none);
}
