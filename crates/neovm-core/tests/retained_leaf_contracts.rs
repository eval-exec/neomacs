//! Compiler-enforced privacy of test-support retained native leaves.

#[cfg(all(feature = "jit", feature = "contract-fixtures"))]
#[path = "thread_safety_ui/support/trybuild_lock.rs"]
mod trybuild_lock;

#[test]
#[cfg(all(feature = "jit", feature = "contract-fixtures"))]
fn retained_leaf_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("tests/retained_leaf_pass/*.rs");
        cases.compile_fail("tests/retained_leaf_ui/*.rs");
    });
}
