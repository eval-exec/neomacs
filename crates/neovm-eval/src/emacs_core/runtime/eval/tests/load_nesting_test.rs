use super::ConsStack;

#[test]
fn push_conses_a_new_head_and_iterates_newest_first() {
    let mut stack = ConsStack::default();
    assert!(stack.is_empty());
    stack.push(1);
    stack.push(2);
    stack.push(3);
    assert_eq!(stack.iter().copied().collect::<Vec<_>>(), vec![3, 2, 1]);
    assert_eq!(stack.to_oldest_first(), vec![1, 2, 3]);
    assert!(
        ConsStack::from_oldest_first([1, 2, 3])
            .iter()
            .eq(stack.iter())
    );
    stack.clear();
    assert!(stack.is_empty());
}

/// A saved head is the list as it was; restoring it is GNU's
/// `record_load_unwind` / `require_unwind` (`Vloads_in_progress = old`).
#[test]
fn restoring_a_saved_head_restores_that_list() {
    let mut stack = ConsStack::default();
    stack.push("outer");
    let saved = stack.clone();
    stack.push("inner");
    assert!(!stack.same_list(&saved));
    stack = saved.clone();
    assert!(stack.same_list(&saved));
    assert_eq!(stack.iter().copied().collect::<Vec<_>>(), vec!["outer"]);
}

/// Two threads interleave: T1 enters, T2 enters, T1 exits, T2 exits. GNU
/// restores each saved list, so T1's exit drops T2's live entry and T2's
/// exit brings back T1's finished one. A truncate-by-length stack would end
/// empty instead.
#[test]
fn an_interleaved_unwind_leaves_the_entry_gnu_leaves() {
    let mut stack = ConsStack::default();
    let t1_saved = stack.clone();
    stack.push("x");
    let t2_saved = stack.clone();
    stack.push("x");
    stack = t1_saved;
    assert!(stack.is_empty(), "T1's exit dropped T2's live entry");
    stack = t2_saved;
    assert_eq!(
        stack.iter().copied().collect::<Vec<_>>(),
        vec!["x"],
        "T2's exit brought back T1's finished entry"
    );
}

#[test]
fn dropping_a_long_list_does_not_recurse() {
    let mut stack = ConsStack::default();
    for i in 0..1_000_000 {
        stack.push(i);
    }
    drop(stack);
}
