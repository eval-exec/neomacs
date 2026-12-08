//! A declaration clock belongs to the Obarray that owns the changed flag.

use super::{Obarray, SymbolInterned, SymbolTrappedWrite, intern};

fn expect_delta(
    owner: &mut Obarray,
    peer: &Obarray,
    delta: u64,
    mutation: impl FnOnce(&mut Obarray),
) {
    let before = owner.special_var_epoch();
    let peer_before = peer.special_var_epoch();
    mutation(owner);
    assert_eq!(owner.special_var_epoch(), before + delta);
    assert_eq!(peer.special_var_epoch(), peer_before);
}

#[test]
fn special_var_epoch_name_and_id_changes_are_owner_local() {
    let mut owner = Obarray::new();
    let mut peer = Obarray::new();
    let name = "special-epoch-owner-name-id";
    let id = intern(name);
    owner.ensure_symbol_id(id);
    peer.ensure_symbol_id(id);
    assert!(!owner.is_special_id(id));
    assert!(!peer.is_special_id(id));

    expect_delta(&mut owner, &peer, 0, |ob| ob.make_non_special(name));
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_special(name));
    expect_delta(&mut owner, &peer, 0, |ob| ob.make_special(name));
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_non_special(name));
    expect_delta(&mut owner, &peer, 0, |ob| ob.make_non_special(name));
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_special_id(id));
    expect_delta(&mut owner, &peer, 0, |ob| ob.make_special_id(id));
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_non_special_id(id));
    expect_delta(&mut owner, &peer, 0, |ob| ob.make_non_special_id(id));

    expect_delta(&mut peer, &owner, 1, |ob| ob.make_special_id(id));
    assert!(peer.is_special_id(id));
    assert!(!owner.is_special_id(id));
    expect_delta(&mut peer, &owner, 1, |ob| ob.make_non_special_id(id));
    assert!(!peer.is_special_id(id));
}

#[test]
fn special_var_epoch_keyword_membership_changes_only_its_owner() {
    let mut owner = Obarray::new();
    let peer = Obarray::new();
    let name = ":special-epoch-owner-keyword";
    let id = intern(name);
    expect_delta(&mut owner, &peer, 1, |ob| {
        ob.get_or_intern(name);
    });
    assert!(owner.is_special_id(id));
    assert!(!peer.is_special_id(id));
    expect_delta(&mut owner, &peer, 0, |ob| {
        ob.get_or_intern(name);
    });
}

#[test]
fn special_var_epoch_forwarder_declaration_changes_only_its_owner() {
    let mut owner = Obarray::new();
    let peer = Obarray::new();
    let id = intern("special-epoch-owner-forwarder");
    owner.ensure_symbol_id(id);
    let fwd = crate::forward::alloc_boolfwd(false);
    expect_delta(&mut owner, &peer, 1, |ob| ob.install_boolfwd(id, fwd));
    assert!(owner.is_special_id(id));
    expect_delta(&mut owner, &peer, 0, |ob| ob.install_boolfwd(id, fwd));
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_non_special_id(id));
    expect_delta(&mut owner, &peer, 1, |ob| ob.install_boolfwd(id, fwd));
}

#[test]
fn special_var_epoch_restored_flags_track_only_declaration_changes() {
    let mut owner = Obarray::new();
    let peer = Obarray::new();
    let id = intern("special-epoch-owner-restored-flags");
    owner.ensure_symbol_id(id);
    let restore = |ob: &mut Obarray, special| {
        assert!(ob.restore_dumped_symbol_flags(
            id,
            SymbolTrappedWrite::Untrapped,
            SymbolInterned::InternedInInitial,
            special,
        ));
    };
    expect_delta(&mut owner, &peer, 0, |ob| restore(ob, false));
    expect_delta(&mut owner, &peer, 1, |ob| restore(ob, true));
    expect_delta(&mut owner, &peer, 0, |ob| restore(ob, true));
    expect_delta(&mut owner, &peer, 0, |ob| {
        assert!(ob.restore_dumped_symbol_flags(
            id,
            SymbolTrappedWrite::Trapped,
            SymbolInterned::Interned,
            true,
        ));
    });
    expect_delta(&mut owner, &peer, 1, |ob| restore(ob, false));
    expect_delta(&mut owner, &peer, 0, |ob| restore(ob, false));
    assert!(!owner.is_special_id(id));
}

#[test]
fn special_var_epoch_clone_has_independent_clock_storage() {
    let mut owner = Obarray::new();
    let peer = Obarray::new();
    let id = intern("special-epoch-owner-clone");
    owner.make_special_id(id);
    let mut cloned = owner.clone();
    assert_eq!(cloned.special_var_epoch(), owner.special_var_epoch());
    assert!(cloned.is_special_id(id));
    expect_delta(&mut cloned, &owner, 1, |ob| ob.make_non_special_id(id));
    assert!(owner.is_special_id(id));
    assert!(!cloned.is_special_id(id));
    let clone_before = cloned.special_var_epoch();
    expect_delta(&mut owner, &peer, 1, |ob| ob.make_non_special_id(id));
    assert_eq!(cloned.special_var_epoch(), clone_before);
    expect_delta(&mut cloned, &owner, 1, |ob| ob.make_special_id(id));
    assert!(!owner.is_special_id(id));
    assert!(cloned.is_special_id(id));
}

#[test]
fn special_var_epoch_test_support_preparation_uses_its_owner() {
    let mut owner = Obarray::new();
    let peer = Obarray::new();
    let id = intern("special-epoch-owner-test-support");
    owner.ensure_symbol_id(id);
    expect_delta(&mut owner, &peer, 1, |ob| {
        ob.prepare_initial_nonmember_for_test(id, false);
    });
    assert!(owner.is_special_id(id));
    expect_delta(&mut owner, &peer, 0, |ob| {
        ob.prepare_initial_nonmember_for_test(id, false);
    });
}
