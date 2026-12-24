//! `char-script-table`'s character ranges by script, indexed once per table
//! state.
//!
//! GNU `set-fontset-font` turns a script symbol into ranges with one
//! `map_char_table` over `char-script-table` per call
//! (`accumulate_script_ranges`, `src/fontset.c`). `setup-default-fontset`
//! makes 124 such calls, so walking the whole table each time dominated
//! Neomacs startup. One walk answers every script instead, and the index
//! stays valid while the table does: every char-table write and every
//! char-table allocation moves the char-table write tick, so (table identity,
//! tick) names one table state even when a new table reuses a collected
//! one's address.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use neovm_text::emacs_core::chartable::{char_table_value_runs, char_table_write_tick};
use neovm_value::value::Value;

/// Inclusive character ranges, ascending.
pub(super) type ScriptRangeList = Arc<[(u32, u32)]>;

/// One table state's ranges, keyed by the script value's identity: GNU
/// compares with `EQ`. Bits only, so the index holds no Lisp reference.
struct ScriptRangeIndex {
    table: usize,
    tick: u64,
    by_script: HashMap<usize, ScriptRangeList>,
}

impl ScriptRangeIndex {
    fn build(table: &Value, tick: u64) -> Self {
        let mut by_script: HashMap<usize, Vec<(u32, u32)>> = HashMap::new();
        for (start, end, value) in char_table_value_runs(table) {
            // Runs lie in 0..=MAX_CHAR, which fits a u32.
            let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) else {
                continue;
            };
            // The runs are maximal and ascending, so each script's list is
            // too: two runs of one value never touch.
            by_script
                .entry(value.bits())
                .or_default()
                .push((start, end));
        }
        Self {
            table: table.bits(),
            tick,
            by_script: by_script
                .into_iter()
                .map(|(script, ranges)| (script, ranges.into()))
                .collect(),
        }
    }

    fn describes(&self, table: &Value, tick: u64) -> bool {
        self.table == table.bits() && self.tick == tick
    }
}

static INDEX: Mutex<Option<ScriptRangeIndex>> = Mutex::new(None);

fn index() -> MutexGuard<'static, Option<ScriptRangeIndex>> {
    // A panicking build stores nothing, so the slot stays coherent.
    INDEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The ranges whose looked-up value in TABLE is `eq` to SCRIPT, ascending;
/// empty when there are none.
pub(super) fn script_ranges(table: &Value, script: Value) -> ScriptRangeList {
    // Read before the walk: a write that lands during it leaves an index
    // under the older tick, which the next lookup rebuilds.
    let tick = char_table_write_tick();
    let mut slot = index();
    if !slot
        .as_ref()
        .is_some_and(|index| index.describes(table, tick))
    {
        *slot = Some(ScriptRangeIndex::build(table, tick));
    }
    slot.as_ref()
        .and_then(|index| index.by_script.get(&script.bits()).cloned())
        .unwrap_or_else(|| Arc::from([]))
}

#[cfg(test)]
#[path = "tests/script_ranges_test.rs"]
mod tests;
