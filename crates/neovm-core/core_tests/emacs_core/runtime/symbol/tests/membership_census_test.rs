//! PEER 5786 step 2: startup census on fresh and pdump-restored Contexts.
//!
//! Dedicated rows, not a per-Context check (lead #6267): every canonical
//! symbol reachable from a function cell, a bound value cell or a plist
//! must be an obarray member, except GNU's documented startup-uninterned
//! spellings. The planted-negative control lives in the value crate
//! (`symbol::membership_audit::tests`), where a non-member can be placed
//! directly.

use neovm_eval::emacs_core::eval::Context;

fn assert_clean(eval: &Context, surface: &str) {
    let violations = eval.obarray().audit_startup_lisp_visibility();
    assert!(
        violations.is_empty(),
        "{surface}: {} Lisp-visible symbols are not obarray members: {:?}",
        violations.len(),
        violations
    );
}

#[test]
fn fresh_context_has_no_lisp_visible_non_members() {
    // The full startup surface, not the thin unit runtime: the unit
    // runtime deliberately omits the DEFSYM boot seeding, so its obarray is
    // not the product image the census is about.
    crate::test_utils::init_test_tracing();
    let eval = crate::emacs_core::load_boot::create_bootstrap_evaluator_cached()
        .expect("bootstrap template should succeed");
    assert_clean(&eval, "fresh bootstrap Context");
}

#[test]
fn pdump_restored_context_has_no_lisp_visible_non_members() {
    crate::test_utils::init_test_tracing();
    let template = crate::emacs_core::load_boot::create_bootstrap_evaluator_cached()
        .expect("bootstrap template should succeed");
    let proof = template.hooks_installed();
    let snapshot = crate::emacs_core::pdump::snapshot_evaluator(&template);
    drop(template);
    let restored = crate::emacs_core::pdump::restore_snapshot(&snapshot, proof)
        .expect("pdump restore should succeed");
    assert_clean(&restored, "pdump-restored Context");
}

/// Regression for #18002 rows 5+6: GNU `parse_modifiers`
/// (`src/keyboard.c:7582-7584`) interns the unmodified base symbol into
/// `obarray` when caching `event-symbol-elements` for a modified event symbol
/// (such as `[s-kp-bar]` in `ns-win.el` / `neo-preload.el`).
#[test]
fn define_key_modified_event_symbol_interns_base_in_obarray() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::load_boot::create_bootstrap_evaluator_cached()
        .expect("bootstrap template should succeed");
    eval.eval_str("(define-key (make-sparse-keymap) [s-neomacs-census-base-key] 'ignore)")
        .expect("define-key succeeds");
    assert_clean(&eval, "after define-key with fresh modified event symbol");
    let soft = eval
        .eval_str("(intern-soft \"neomacs-census-base-key\")")
        .expect("intern-soft");
    assert!(
        soft.is_truthy(),
        "base symbol must be an obarray member after parse_modifiers"
    );
}
