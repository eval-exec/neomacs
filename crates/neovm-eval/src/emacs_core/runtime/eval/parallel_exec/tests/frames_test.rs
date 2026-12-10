//! The owner root vocabulary (`RootGroup`).

use super::frames::*;

#[test]
fn root_group_names_are_the_canonical_e3_roster() {
    let names = RootGroup::ALL
        .iter()
        .map(|group| group.name())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "vm_frames",
            "eval_temp",
            "bc",
            "jit_window",
            "handlers",
            "specpdl",
            "misc",
        ]
    );
}
