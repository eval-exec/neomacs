//! Private `GroupTurn` cell.
//!
//! `TurnCell::publish` is the only store. `ControlState::set_era_turn` is the
//! only caller, and it signals era-idle waiters before releasing
//! `Control.state`. Whole-era replacement goes through [`replace_era`], and
//! `ControlState::install_era` signals the same waiters.

use super::{EraState, GroupTurn};

/// `GroupTurn` storage. The field is private to this module, so `era.turn =`
/// does not compile in `scheduler.rs`.
#[derive(Clone, Copy, Debug)]
pub(super) struct TurnCell {
    turn: GroupTurn,
}

impl TurnCell {
    pub(super) fn new(turn: GroupTurn) -> Self {
        Self { turn }
    }

    pub(super) fn get(self) -> GroupTurn {
        self.turn
    }

    pub(super) fn publish(&mut self, turn: GroupTurn) {
        self.turn = turn;
    }
}

/// Swap the era state. The caller signals waiters before it drops the mutex.
pub(super) fn replace_era(slot: &mut EraState, next: EraState) -> EraState {
    std::mem::replace(slot, next)
}
