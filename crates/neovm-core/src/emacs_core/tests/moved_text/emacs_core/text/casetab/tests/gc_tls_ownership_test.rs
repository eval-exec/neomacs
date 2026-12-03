use super::*;

use neovm_edit::buffer::buffer::BUFFER_SLOT_CASE_TABLE;
use neovm_value::error::LispCondition;
use neovm_value::error::expect_args;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::intern::{SymId, intern};
use neovm_value::tagged::SymbolMode;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crate::emacs_core::casetab_entries::builtin_set_case_table;
use crate::emacs_core::casetab_entries::builtin_set_standard_case_table;
use crate::emacs_core::casetab_entries::builtin_standard_case_table;
use crate::emacs_core::eval::Context;
use neovm_value::value::Value;

use neovm_text::emacs_core::casetab::*;

#[test]
fn gc_tls_ownership_casetab_new_heap_reset_drops_old_values() {
    {
        let mut first = crate::test_utils::new_context();
        let value = populate(&mut first);
        assert!(roots(&first).iter().any(|root| root.bits() == value.bits()));
    }
    let mut next = crate::test_utils::new_context();
    assert!(
        roots(&next)
            .iter()
            .all(|value| !value.is_heap_object()
                || next.tagged_heap().owns_heap_value_for_test(*value)),
        "new-heap reset retained a value from the dropped heap"
    );
    next.gc_collect_exact();
}

#[test]
fn gc_tls_ownership_casetab_excludes_another_live_heap() {
    let first = crate::test_utils::new_context();
    let parked_first = first.park_for_test();
    let mut second = crate::test_utils::new_context();
    let value = populate(&mut second);
    assert!(
        roots(&second)
            .iter()
            .any(|root| root.bits() == value.bits())
    );
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    assert!(
        roots(&first)
            .iter()
            .all(|value| !value.is_heap_object()
                || first.tagged_heap().owns_heap_value_for_test(*value)),
        "GC roots contain a value belonging to another live Context"
    );
    first.gc_collect_exact();
    drop(first);
    let mut second = parked_second.resume_for_test().expect("resume second");
    second.setup_thread_locals();
    second.gc_collect_exact();
    assert!(second.tagged_heap().owns_heap_value_for_test(value));
}

#[test]
fn gc_tls_ownership_casetab_activation_preserves_explicit_cache_semantics() {
    let mut first = crate::test_utils::new_context();
    let standard = builtin_standard_case_table(&mut first, vec![]).unwrap();
    builtin_set_case_table(&mut first, vec![standard]).unwrap();
    let canon = buffer_case_canon_table(first.edit.buffers.current_buffer().unwrap()).unwrap();
    first.setup_thread_locals();
    assert_eq!(
        buffer_case_canon_table(first.edit.buffers.current_buffer().unwrap())
            .unwrap()
            .bits(),
        canon.bits(),
        "activation populated a previously empty standard-table cache"
    );
    builtin_set_standard_case_table(&mut first, vec![standard]).unwrap();
    assert_eq!(
        buffer_case_canon_table(first.edit.buffers.current_buffer().unwrap())
            .unwrap()
            .bits(),
        canon.bits(),
        "installing the standard table must retain its actual search translation"
    );
    let parked_first = first.park_for_test();
    let second = crate::test_utils::new_context();
    let _parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    first.setup_thread_locals();
    assert_eq!(
        buffer_case_canon_table(first.edit.buffers.current_buffer().unwrap())
            .unwrap()
            .bits(),
        canon.bits(),
        "activation changed the installed standard table's search translation"
    );
    assert!(
        roots(&first)
            .iter()
            .any(|root| root.bits() == standard.bits())
    );
    first.gc_collect_exact();
}

fn populate(ctx: &mut Context) -> Value {
    let table = builtin_standard_case_table(ctx, vec![]).unwrap();
    builtin_set_standard_case_table(ctx, vec![table]).unwrap()
}

fn roots(ctx: &Context) -> Vec<Value> {
    let mut roots = Vec::new();
    collect_casetab_gc_roots(&mut roots, ctx.tagged_heap().tagged_heap_identity());
    roots
}
