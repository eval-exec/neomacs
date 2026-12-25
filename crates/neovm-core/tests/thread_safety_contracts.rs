//! Compile-time contracts for the thread-safety ownership boundaries.

#[cfg(feature = "contract-fixtures")]
#[path = "thread_safety_ui/support/fixture_target.rs"]
mod fixture_target;

#[cfg(feature = "contract-fixtures")]
#[path = "thread_safety_ui/support/trybuild_lock.rs"]
mod trybuild_lock;

#[cfg(feature = "contract-fixtures")]
fn context_cases(target: fixture_target::FixtureTarget) -> &'static str {
    use fixture_target::FixtureTarget;
    match target {
        FixtureTarget::Arm64MacOs => "tests/thread_safety_ui/arm64_macos/flow_word/context_*.rs",
        FixtureTarget::Common => "tests/thread_safety_ui/flow_word/context_*.rs",
    }
}

#[test]
#[cfg(feature = "contract-fixtures")]
fn thread_safety_compile_contracts() {
    use fixture_target::FixtureTarget;

    trybuild_lock::with_cases(|cases| {
        let target = FixtureTarget::current();
        // An ARM diagnostic overlay includes the unchanged common fixture body.
        // Overlays compile only on their own target: the macOS compile-contracts
        // job gates them, and a Linux bless can never rewrite a macOS golden.
        for fixture in target.fixtures(
            "tests/thread_safety_ui",
            "tests/thread_safety_ui/arm64_macos/generic",
        ) {
            cases.compile_fail(fixture);
        }
        // This control must compile: missing GC shim dependencies must never be
        // accepted as a confinement failure, including during snapshot overwrite.
        cases.pass("tests/thread_safety_ui/support/scan_contract_pass.rs");
        // A completed method has no public retirement Drop obligation to leak.
        // This fixture type-checks only; runtime coherence is admission_header coverage.
        cases.pass("tests/thread_safety_pass/obarray_writer_method_forget.rs");
        cases.pass("tests/thread_safety_pass/host_input_publisher.rs");
        // Context's diagnostics reflect the platform's field bounds.
        cases.compile_fail(context_cases(target));
        // `escape_roots_requires_an_impl.rs` (a ticketed owner escape may return
        // only a type that names the Lisp values it holds outside the Context:
        // `EscapeRoots`, no fallback impl) runs through the directory scan above.
    });
}

// RB-B1: the non-swappable obarray-view capability. Kept in its own runner so
// a local bless of this one golden cannot rewrite the larger thread-safety
// family.
#[test]
#[cfg(feature = "contract-fixtures")]
fn obarray_view_swap_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.compile_fail("tests/thread_safety_ui/obarray_view_cannot_be_swapped.rs");
        // E0499: the nest borrows the outer Context for the whole scope.
        cases.compile_fail("tests/thread_safety_ui/nest_foreign_heap_borrows_the_context.rs");
    });
}

// rt A3 2c (d): non-swappable BufferManagerMut / EditRuntimeMut capabilities.
// Kept in its own runner so local golden blesses cannot touch other suites.
#[test]
#[cfg(feature = "contract-fixtures")]
fn buffer_manager_view_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("tests/buffer_manager_view_pass/*.rs");
        cases.compile_fail("tests/buffer_manager_view_ui/*.rs");
        cases.compile_fail("tests/regex_coord_ui/*.rs");
        // 81e c3: the scan-scoped syntax admission's compile-fail fixtures
        // live in the existing runner so no extra integration test binary is
        // created and the compile-contracts job still selects them.
        cases.compile_fail("tests/syntax_scan_admission_ui/*.rs");
    });
}

// The sole-owner eval phase's fixtures sit next to its unit tests, but the
// runner lives here: trybuild compiles them against the non-test lib, so the
// contract jobs need no opt-level-2 build of the whole lib unit-test binary.
#[test]
#[cfg(feature = "contract-fixtures")]
fn sole_owner_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("../neovm-eval/src/emacs_core/runtime/eval/tests/sole_owner_pass/*.rs");
        cases.compile_fail("../neovm-eval/src/emacs_core/runtime/eval/tests/sole_owner_ui/*.rs");
    });
}

// The parallel-Lisp contract runners below lived in the `core` binary, which
// no contract job builds with `contract-fixtures`, so CI never ran them. Their
// files and fixtures stay where they are.
#[path = "p2ht_contracts.rs"]
mod p2ht_contracts;

#[path = "pentry_contracts.rs"]
mod pentry_contracts;

#[path = "pentry_e2_loan_contracts.rs"]
mod pentry_e2_loan_contracts;

#[path = "e51_turn_contracts.rs"]
mod e51_turn_contracts;

#[path = "e4p2_slab_lease_contracts.rs"]
mod e4p2_slab_lease_contracts;

#[path = "load_turn_contracts.rs"]
mod load_turn_contracts;

#[cfg(feature = "contract-fixtures")]
#[test]
fn nmjit_n1_sketch_compile_contracts() {
    // The sketches have no engine dependency. A trybuild driver in this crate
    // inherits all core dependencies and rebuilds them for its diagnostic flags,
    // so use an isolated specification workspace without changing any client.
    //
    // Keep its target directory outside `crates/neovm-core` so parallel
    // `trybuild` tests fingerprinting `neovm-core/build.rs` cannot race with
    // `rustc`'s transient `raw-dylibs` directories under
    // `tests/nmjit-type-contracts/target` and fail with ENOENT.
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = manifest_dir.join("tests/nmjit-type-contracts/Cargo.toml");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            manifest_dir
                .parent()
                .and_then(std::path::Path::parent)
                .expect("workspace root above crates/neovm-core")
                .join("target")
        })
        .join("nmjit-type-contracts");
    let status = std::process::Command::new(env!("CARGO"))
        .args(["nextest", "run", "--locked", "--manifest-path"])
        .arg(manifest)
        .arg("--target-dir")
        .arg(&target_dir)
        .args(["--test", "contracts", "--no-capture"])
        .status()
        .expect("launch isolated N1 sketch contracts");
    assert!(
        status.success(),
        "N1 sketch compiler contract failed: {status}"
    );
}

#[path = "host_effect_contracts.rs"]
mod host_effect_contracts;

#[path = "intern_shared_contracts.rs"]
mod intern_shared_contracts;

#[path = "jit_grace_contracts.rs"]
mod jit_grace_contracts;

#[path = "poller_registration_contracts.rs"]
mod poller_registration_contracts;

#[test]
#[cfg(feature = "contract-fixtures")]
fn p15_threading_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        // The lower-source fixtures compile the production payload/id definitions;
        // private facade fixtures additionally name the actual allocator/handles.
        // The pass control ensures a missing shim dependency is never accepted as
        // the intended identity, constructor or ownership rejection. Completion
        // cases include the real token/consuming manager methods and the unchanged
        // Control::finish source; scheduler/World neighbours are compile-only glue.
        cases.pass("tests/p15_threading_pass/*.rs");
        for fixture in fixture_target::FixtureTarget::current().fixtures(
            "tests/p15_threading_ui",
            "tests/p15_threading_ui/arm64_macos",
        ) {
            cases.compile_fail(fixture);
        }
    });
}

/// GH #983: a live menu-bar generation exists only because the evaluator's
/// dispatch table minted it. A consumer cannot build one from an integer,
/// write the struct literal, or advance a value by hand.
#[cfg(feature = "contract-fixtures")]
#[test]
fn menu_bar_generation_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("tests/menu_bar_generation_pass/*.rs");
        cases.compile_fail("tests/menu_bar_generation_ui/*.rs");
    });
}

#[cfg(feature = "contract-fixtures")]
#[test]
fn split_t2_storage_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("tests/split_t2_pass/metadata_only.rs");
        cases.compile_fail("tests/split_t2_ui/*.rs");
    });
}

/// GH #986: a Lisp posn payload becomes a typed pixel only through
/// `from_lisp_payload`, and a number in a publication's own units becomes a
/// frame pixel only through `FramePx::round`.
#[cfg(feature = "contract-fixtures")]
#[test]
fn posn_pixel_space_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        cases.pass("tests/posn_pixel_space_pass/*.rs");
        cases.compile_fail("tests/posn_pixel_space_ui/*.rs");
    });
}
