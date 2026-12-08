//! The host-mirror identity table and the obarray's alias mask (Option S r4,
//! lead #22248 B1 and M5).

use crate::intern::{intern, make_uninterned_symbol};
use crate::symbol::{
    DumpedCell, DumpedSymbolFlags, HOST_MIRRORED_VARIABLES, HostMirrorMask, LispSymbol, Obarray,
    SymbolInterned, SymbolTrappedWrite, host_mirror_ids,
};
use crate::value::Value;

/// A mirrored variable is known by identity: each canonical id has its own
/// bit, and an uninterned symbol with the same name is a different variable
/// with no bit (B1: a name match let `kill-local-variable` of the namesake
/// clear the bit of the real local).
#[test]
fn a_host_mirror_bit_belongs_to_the_interned_symbol_only() {
    for (index, name) in HOST_MIRRORED_VARIABLES.iter().enumerate() {
        let id = intern(name);
        assert_eq!(host_mirror_ids().index_of(id), Some(index), "{name}");
        assert_eq!(host_mirror_ids().id(index), id, "{name}");
        assert_eq!(
            HostMirrorMask::of_symbol(id).indices().collect::<Vec<_>>(),
            vec![index],
            "{name}"
        );
        let namesake = make_uninterned_symbol(name);
        assert_eq!(host_mirror_ids().index_of(namesake), None, "{name}");
        assert!(HostMirrorMask::of_symbol(namesake).is_empty(), "{name}");
    }
    assert!(HostMirrorMask::of_symbol(intern("neovm--not-mirrored")).is_empty());
    assert_eq!(
        HostMirrorMask::ALL.indices().count(),
        HOST_MIRRORED_VARIABLES.len()
    );
}

/// `make_alias` of a mirrored variable sets its alias bit, and a dump, which
/// restores alias cells without `make_alias`, recounts it
/// (`recompute_host_mirror_alias_mask`). An alias of another variable, or a
/// mirrored name's uninterned namesake, sets nothing.
#[test]
fn the_alias_mask_is_set_live_and_recounted_after_a_dump() {
    let inhibit_quit = intern("inhibit-quit");
    let index = host_mirror_ids()
        .index_of(inhibit_quit)
        .expect("inhibit-quit is mirrored");
    let target = intern("neovm--hm-alias-target");

    let mut live = Obarray::new();
    live.make_alias(intern("neovm--hm-plain-alias"), target)
        .expect("plain alias");
    live.make_alias(make_uninterned_symbol("inhibit-quit"), target)
        .expect("namesake alias");
    assert!(live.host_mirror_alias_mask().is_empty());
    live.make_alias(inhibit_quit, target)
        .expect("a fresh obarray's inhibit-quit is a plain cell");
    assert_eq!(
        live.host_mirror_alias_mask().indices().collect::<Vec<_>>(),
        vec![index]
    );

    let flags = DumpedSymbolFlags::new(
        SymbolTrappedWrite::Untrapped,
        SymbolInterned::InternedInInitial,
        true,
    );
    let symbol = |id, cell| LispSymbol::from_dump(id, flags, cell, Value::NIL, Value::NIL);
    let quit_flag = intern("quit-flag");
    let dumped = Obarray::from_dump(
        vec![
            (
                inhibit_quit,
                symbol(inhibit_quit, DumpedCell::Alias(target)),
            ),
            (quit_flag, symbol(quit_flag, DumpedCell::Plain(Value::NIL))),
            (target, symbol(target, DumpedCell::Plain(Value::NIL))),
        ],
        Vec::new(),
        Vec::new(),
        0,
    )
    .expect("dump restores");
    assert_eq!(
        dumped
            .host_mirror_alias_mask()
            .indices()
            .collect::<Vec<_>>(),
        vec![index],
        "the dumped alias is found, the plain mirrored cell is not"
    );
}
