//! `GroupTurn` and whole-era stores notify era-idle waiters.
//!
//! `TurnCell::publish` and `replace_era` live in `green/scheduler/era_turn.rs`.
//! `scheduler.rs` must not assign `.turn`, replace `.era`, or send a `Wake`
//! outside `try_send_wake`.
//!
//! Negative case: a `.turn =` store, a second `.publish(`, a `mem::replace`
//! of the era, or a `Wake` `try_send` outside `try_send_wake` must fail this
//! guard.

use super::architecture_production_source_roots::production_file_in;

fn scheduler_source(relative: &str) -> String {
    let path = production_file_in("neovm-eval", relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn fail_lines(source: &str, predicate: impl Fn(&str) -> bool) -> Vec<String> {
    source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| predicate(line).then(|| format!("{}: {line}", index + 1)))
        .collect()
}

#[test]
fn architecture_era_turn_store_and_wake_send_stay_in_the_publisher() {
    let scheduler = scheduler_source("emacs_core/runtime/eval/green/scheduler.rs");
    let exit = scheduler_source("emacs_core/runtime/eval/green/scheduler/completion_exit.rs");
    let cell = scheduler_source("emacs_core/runtime/eval/green/scheduler/era_turn.rs");

    let turn_stores = fail_lines(&scheduler, |line| {
        let code = line.split("//").next().unwrap_or(line);
        code.contains(".turn =") || code.contains("state.era =")
    });
    assert!(
        turn_stores.is_empty(),
        "turn/era stores belong in era_turn.rs: {turn_stores:?}"
    );
    let exit_stores = fail_lines(&exit, |line| {
        let code = line.split("//").next().unwrap_or(line);
        code.contains(".turn =") || code.contains(".era =") || code.contains("mem::replace")
    });
    assert!(
        exit_stores.is_empty(),
        "completion_exit must not store the era: {exit_stores:?}"
    );
    assert!(
        !scheduler.contains("mem::replace"),
        "mem::replace of the era belongs in era_turn.rs"
    );
    assert!(
        cell.contains("fn publish") && cell.contains("fn replace_era"),
        "era_turn.rs must own publish and replace_era"
    );

    let wake_sends = fail_lines(&scheduler, |line| {
        let code = line.split("//").next().unwrap_or(line);
        code.contains(".try_send(wake)")
    });
    assert_eq!(
        wake_sends.len(),
        1,
        "Wake try_send stays inside try_send_wake: {wake_sends:?}"
    );
    let sender_uses = fail_lines(&scheduler, |line| {
        line.contains("baton_sender(") && !line.contains("fn baton_sender")
    });
    assert_eq!(
        sender_uses.len(),
        1,
        "baton_sender stays inside try_send_wake: {sender_uses:?}"
    );
    let publishes = fail_lines(&scheduler, |line| line.contains(".publish("));
    assert_eq!(
        publishes.len(),
        1,
        "TurnCell::publish stays inside set_era_turn: {publishes:?}"
    );
}
