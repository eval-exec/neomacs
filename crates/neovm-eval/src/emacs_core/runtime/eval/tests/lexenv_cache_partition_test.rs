//! The lexenv assq cache reserves its last two slots for nil and t.
//!
//! GNU `eval_sub` consults the lexical environment for constants too: a
//! crafted environment binds them (`(eval 'nil '((nil . 42)))` -> 42), so the
//! cache still stores their answers.  But the DEFSYM const prefix assigns
//! fixed ids, and the old low-nibble index let a hot dynamic symbol evict the
//! nil entry on every iteration of `(while (re-search-forward ... nil t))`.
//! These tests pin the partition and the GNU constant-binding behaviour.

use super::*;
use crate::emacs_core::Context;
use neovm_value::intern::{NIL_SYM_ID, SymId, T_SYM_ID, intern};
use neovm_value::value::Value;

#[test]
fn constant_slots_are_reserved_from_every_dynamic_symbol() {
    let lexenv_bits = 0x1234_5678_9abc_usize;
    for id in 0..256u32 {
        // SAFETY: test placeholder id, never resolved (peer seal N8).
        let sym = unsafe { SymId::from_raw(id) };
        let slot = lexenv_assq_slot(lexenv_bits, sym);
        match LexenvConstant::from_sym_id(sym) {
            Some(constant) => {
                assert_eq!(constant.symbol(), sym);
                assert_eq!(slot, constant.slot());
                assert!(id < 2, "SymId({id}) classified as a constant");
            }
            None => {
                assert!(id >= 2, "seed SymId({id}) classified as dynamic");
                assert!(
                    slot < LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS,
                    "dynamic SymId({id}) landed in a constant slot at {slot}"
                );
            }
        }
    }
}

#[test]
fn colliding_dynamic_read_keeps_the_cached_constant_answer() {
    let ev = Context::new(crate::test_utils::unit_runtime());
    let lexenv = Value::NIL;
    assert!(ev.lexenv_lookup_cached_in(lexenv, NIL_SYM_ID).is_none());

    // The top-level environment contributes no pointer bits to the old
    // `mixed & 15` index, and the multiplier is 1 modulo 16, so every id
    // congruent to 0 (mod 16) used to land in nil's slot.  Interning a few
    // names finds one regardless of the process-global registry state.
    let mut colliding = None;
    for probe in 0..64 {
        let sym = intern(&format!("lexenv-cache-partition-probe-{probe}"));
        if sym.to_raw() & 15 == 0 {
            colliding = Some(sym);
            break;
        }
    }
    let colliding = colliding.expect("64 probes must include an id congruent to 0 (mod 16)");
    assert!(ev.lexenv_lookup_cached_in(lexenv, colliding).is_none());

    let entry = ev.lexenv_assq_cache.entries[LexenvConstant::Nil.slot()]
        .get()
        .expect("the dynamic lookup evicted nil's cached answer");
    assert_eq!(entry.symbol, NIL_SYM_ID);
    assert_eq!(entry.lexenv_bits, lexenv.bits());
    assert!(entry.cell.is_nil());
}

#[test]
fn crafted_lexenv_constant_binding_survives_dynamic_reads() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        ev.eval_str("(eval 'nil '((nil . 42)))").unwrap(),
        Value::fixnum(42)
    );
    assert_eq!(
        ev.eval_str("(eval 't '((t . 43)))").unwrap(),
        Value::fixnum(43)
    );
    ev.eval_str("(defvar lexenv-cache-partition-dynamic 7)")
        .unwrap();
    // A quoted alist is a constant object, so all four reads use the same
    // environment identity and the cache answers from its dedicated slots.
    let result = ev
        .eval_str(
            "(let ((env '((nil . 42) (t . 43))))
               (list (eval 'nil env)
                     (eval 'lexenv-cache-partition-dynamic env)
                     (eval 'nil env)
                     (eval 't env)))",
        )
        .unwrap();
    assert_eq!(
        result,
        Value::list(vec![
            Value::fixnum(42),
            Value::fixnum(7),
            Value::fixnum(42),
            Value::fixnum(43),
        ])
    );
}

#[test]
fn omitted_fixed_subr_nil_padding_uses_constant_fast_path_and_honors_crafted_lexenv() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    // Dynamic binding (non-lexical): omitted optional slots evaluate to nil.
    assert_eq!(
        ev.eval_str("(eval '(substring \"abcdef\" 2) nil)").unwrap(),
        Value::string("cdef")
    );
    // Normal lexical environment without `nil` binding: populates dedicated slot 14
    // with a negative answer and pads omitted slots with nil.
    assert_eq!(
        ev.eval_str(
            "(eval '(let ((x 2)) (list (substring \"abcdef\" x) (substring \"abcdef\" x))) t)"
        )
        .unwrap(),
        Value::list(vec![Value::string("cdef"), Value::string("cdef")])
    );
    // Crafted lexical environment binding `nil`: omitted fixed-subr slots
    // (both single-slot and multi-slot suffixes) and explicit `nil` arguments
    // must observe the lexical binding AND live `setcdr` mutations to that
    // binding cell (GNU eval.c:2686-2689).
    let crafted = ev
        .eval_str(
            "(let ((env (list (cons nil 4) (cons 'x 1))))
               (let ((single-omitted (eval '(substring \"abcdef\" x) env))
                     (two-omitted (eval '(substring \"abcdef\") env)))
                 (setcdr (car env) 5)
                 (let ((after-setcdr (eval '(substring \"abcdef\" x) env))
                       (explicit-nil (eval '(list x nil) env)))
                   (setcdr (car env) 99)
                   (let ((two-omitted-oob
                          (condition-case err
                              (eval '(substring \"abcdef\") env)
                            (error err))))
                     (list single-omitted
                           two-omitted
                           after-setcdr
                           explicit-nil
                           two-omitted-oob)))))",
        )
        .unwrap();
    assert_eq!(
        crafted,
        Value::list(vec![
            Value::string("bcd"),
            Value::string(""),
            Value::string("bcde"),
            Value::list(vec![Value::fixnum(1), Value::fixnum(5)]),
            Value::list(vec![
                Value::symbol("args-out-of-range"),
                Value::string("abcdef"),
                Value::fixnum(99),
                Value::fixnum(99),
            ]),
        ])
    );
}

#[test]
fn park_owner_and_resume_owner_clear_lexenv_caches() {
    use super::super::LexenvSpecialCacheEntry;

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let sym = intern("e8p4-lexenv-park-clear-sym");
    let binding = Value::cons(Value::from_sym_id(sym), Value::fixnum(123));
    let lexenv = Value::cons(binding, Value::T);
    let lexenv_bits = lexenv.bits();
    let slot = lexenv_assq_slot(lexenv_bits, sym);

    // Populate both raw-address-keyed lexenv caches before parking.
    assert_eq!(
        ev.lexenv_lookup_cached_in(lexenv, sym),
        Some(Value::fixnum(123))
    );
    ev.lexenv_special_cache.push(LexenvSpecialCacheEntry {
        lexenv_bits,
        symbol: sym,
        declared_special: true,
    });
    assert!(
        ev.lexenv_assq_cache
            .find_at(slot, lexenv_bits, sym)
            .is_some()
    );
    assert_eq!(ev.lexenv_special_cache.find(lexenv_bits, sym), Some(true));

    // Parking MUST clear both caches so no unrooted cons addresses sit in a
    // parked Context while another thread collects and recycles cons cells.
    let parked = ev.park_owner();
    assert!(
        ev.lexenv_assq_cache
            .find_at(slot, lexenv_bits, sym)
            .is_none(),
        "park_owner must clear lexenv_assq_cache"
    );
    assert!(
        ev.lexenv_special_cache.find(lexenv_bits, sym).is_none(),
        "park_owner must clear lexenv_special_cache"
    );

    // Repopulate to verify resume_owner also clears defensively on resume.
    assert_eq!(
        ev.lexenv_lookup_cached_in(lexenv, sym),
        Some(Value::fixnum(123))
    );
    ev.lexenv_special_cache.push(LexenvSpecialCacheEntry {
        lexenv_bits,
        symbol: sym,
        declared_special: true,
    });
    ev.resume_owner(parked);
    assert!(
        ev.lexenv_assq_cache
            .find_at(slot, lexenv_bits, sym)
            .is_none(),
        "resume_owner must clear lexenv_assq_cache"
    );
    assert!(
        ev.lexenv_special_cache.find(lexenv_bits, sym).is_none(),
        "resume_owner must clear lexenv_special_cache"
    );
}
