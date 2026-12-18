//! Compile-fail contracts for the dormant era-loan types.
//!
//! Each negative names the product type. The mutation control changes exactly
//! one bound in the helper, or removes `unsafe` from a copy of the constructor
//! line, and the same call then type-checks. E1's `pentry_ui` / `pentry_pass`
//! fixtures are not part of this runner.

#![cfg_attr(
    feature = "contract-fixtures",
    expect(clippy::disallowed_methods, reason = "test scratch under tempdir")
)]

#[cfg(feature = "contract-fixtures")]
#[path = "thread_safety_ui/support/fixture_target.rs"]
mod fixture_target;

#[test]
#[cfg(feature = "contract-fixtures")]
fn pentry_e2_loan_compile_contracts() {
    use std::fs;
    use std::path::PathBuf;

    // trybuild runs queued cases after its closure returns.
    let mutation_scratch = neomacs_test_env::TestScratchDir::new("contract-e2-loan")
        .expect("create contract mutation scratch");

    super::trybuild_lock::with_cases(|cases| {
        let target = fixture_target::FixtureTarget::current();
        for fixture in target
            .fixtures(
                "tests/pentry_e2_loan_ui",
                "tests/pentry_e2_loan_ui/arm64_macos",
            )
            .into_iter()
            .filter(|fixture| {
                // Transfer fixtures have their own runner so a bless of those
                // stderrs cannot rewrite the loan goldens.
                fixture
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        !name.starts_with("transfer_") && !name.starts_with("receipt_")
                    })
            })
        {
            cases.compile_fail(fixture);
        }
        cases.pass("tests/pentry_e2_loan_pass/world_loan_is_send.rs");

        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let bounds =
            fs::read_to_string(manifest.join("tests/pentry_e2_loan_ui/support/loan_bounds.rs"))
                .expect("loan bound helper");
        let product = fs::read_to_string(
            manifest.join("../neovm-value/src/tagged/gc/mutator_registration/world_loan.rs"),
        )
        .expect("real loan seam");
        let output = mutation_scratch.path();

        let bound_mutations = [
            (
                "world_identity_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "world_identity_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "symbol_root_designators_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "symbol_root_designators_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "world_loan_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "world_loan_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "world_loan_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "custody_unentered_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
        ];
        for (name, before, after) in bound_mutations {
            assert_eq!(bounds.matches(before).count(), 1, "one bound for {name}");
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated mutation directory");
            fs::write(
                directory.join("loan_bounds.rs"),
                bounds.replacen(before, after, 1),
            )
            .expect("mutated bound helper");
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("negative fixture body");
            let fixture = fixture.replace("support/loan_bounds.rs", "loan_bounds.rs");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture).expect("negative body against the mutated bound");
            cases.pass(path);
        }

        // The product constructors are `unsafe fn`. Dropping that word from a
        // one-line copy of each signature makes the same call compile. The
        // negative fixtures above call the real functions and must not.
        let constructor_mutations = [
            (
                "world_identity_new_requires_unsafe",
                "pub unsafe fn new(address: usize) -> Self {",
                "struct WorldIdentity(usize);\n\
             impl WorldIdentity {\n    \
             pub fn new(address: usize) -> Self { Self(address) }\n}\n\
             fn main() { let _identity = WorldIdentity::new(0); }\n",
            ),
            (
                "symbol_root_designators_new_requires_unsafe",
                "world: WorldIdentity,",
                "struct WorldIdentity(usize);\n\
             struct SymbolRootDesignators(WorldIdentity);\n\
             impl WorldIdentity {\n    \
             pub fn new(address: usize) -> Self { Self(address) }\n}\n\
             impl SymbolRootDesignators {\n    \
             pub fn new(world: WorldIdentity) -> Self { Self(world) }\n}\n\
             fn main() {\n    \
             let _roots = SymbolRootDesignators::new(WorldIdentity::new(0));\n}\n",
            ),
        ];
        assert_eq!(
            product
                .matches("pub unsafe fn new(address: usize) -> Self {")
                .count(),
            1,
            "WorldIdentity::new stays a single unsafe constructor"
        );
        assert_eq!(
            product.matches("pub unsafe fn new(").count(),
            2,
            "both identity constructors stay unsafe"
        );
        for (name, before, mutated_body) in constructor_mutations {
            assert!(
                product.contains(before),
                "constructor source for {name} must contain {before}"
            );
            assert!(!before.contains('\n'));
            assert!(
                !mutated_body.contains("unsafe"),
                "mutation must drop unsafe for {name}"
            );
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated constructor mutation directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, mutated_body).expect("safe copy of the constructor call");
            cases.pass(path);
        }

        // L5 custody. S2 waits on the held heap-loan receiver. S4 stays with the
        // held keeper thread. Each control changes one line, or drops one bound.
        let entry = manifest.join("../neovm-eval/src/emacs_core/runtime/eval/parallel_entry");
        let custody = fs::read_to_string(entry.join("keeper_custody.rs")).expect("keeper custody");
        let capability =
            fs::read_to_string(entry.join("capability.rs")).expect("capability source");
        let stop_scope =
            fs::read_to_string(manifest.join(
                "../neovm-value/src/tagged/gc/mutator_registration/custody_brand/stop_scope.rs",
            ))
            .expect("stop scope");
        let reservation = fs::read_to_string(manifest.join(
            "../neovm-value/src/tagged/gc/mutator_registration/custody_brand/reservation.rs",
        ))
        .expect("unentered reservation");

        let fixture_mutations = [
            (
                "custody_suspended_lend",
                "keeper: SuspendedKeeper<'static, 'static>,",
                "keeper: StoppedKeeper<'static, 'static>,",
            ),
            (
                "custody_notice_as_return",
                "notice: CustodyFailureNotice)",
                "notice: ReturnedSerialTicket)",
            ),
            (
                "custody_two_scope",
                "with_stop_scope(|inner| unify(&outer, &inner));",
                "unify(&outer, &outer);",
            ),
        ];
        for (name, before, after) in fixture_mutations {
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("negative fixture body");
            assert_eq!(fixture.matches(before).count(), 1, "one line for {name}");
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated custody mutation directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture.replacen(before, after, 1)).expect("one-line custody control");
            cases.pass(path);
        }

        {
            let name = "custody_scope_escape";
            let before = "body: impl for<'g> FnOnce(&mut SerialContext<'g, 'g, 'heap, 'owner>, BatonWitness<'g, 'heap, 'owner>) -> R,";
            let after = "body: impl FnOnce(&mut SerialContext<'static, 'static, 'heap, 'owner>, BatonWitness<'static, 'heap, 'owner>) -> R,";
            assert_eq!(capability.matches(before).count(), 1, "one scope bound");
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated scope directory");
            fs::write(
                directory.join("capability.rs"),
                capability.replacen(before, after, 1),
            )
            .expect("scope bound removed");
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("scope escape fixture");
            let fixture = fixture.replace(
                "../../../neovm-eval/src/emacs_core/runtime/eval/parallel_entry/capability.rs",
                "capability.rs",
            );
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture).expect("scope escape against the static bound");
            cases.pass(path);
        }

        {
            let name = "custody_cross_scope";
            let before = "    stop: PhantomData<fn(&'s mut ()) -> &'s mut ()>,";
            let after = "    stop: PhantomData<&'s ()>,";
            assert_eq!(
                custody.matches(before).count(),
                1,
                "one invariant request marker"
            );
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated cross-scope directory");
            fs::write(
                directory.join("keeper_custody.rs"),
                custody.replacen(before, after, 1),
            )
            .expect("request marker made covariant");
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("cross-scope fixture");
            let fixture = fixture.replace(
                "../../../neovm-eval/src/emacs_core/runtime/eval/parallel_entry/keeper_custody.rs",
                "keeper_custody.rs",
            );
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture).expect("cross-scope against the covariant marker");
            cases.pass(path);
        }

        let signature =
            "pub fn with_stop_scope<R>(body: impl for<'s> FnOnce(StopScope<'s>) -> R) -> R {";
        assert_eq!(
            stop_scope.matches(signature).count(),
            1,
            "one generative stop scope"
        );
        assert!(!signature.contains('\n'));
        let standalone = [
            (
                "custody_stop_scope_escape",
                "use std::marker::PhantomData;\n\
             struct StopScope<'s>(PhantomData<fn(&'s mut ()) -> &'s mut ()>);\n\
             fn with_stop_scope<R>(body: impl FnOnce(StopScope<'static>) -> R) -> R {\n    \
             body(StopScope(PhantomData))\n}\n\
             fn main() {\n    \
             let _escaped: StopScope<'static> = with_stop_scope(|scope| scope);\n}\n",
            ),
            (
                "custody_unentered_has_no_constructor",
                "struct UnenteredReservation;\n\
             impl UnenteredReservation {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _reservation = UnenteredReservation::new(); }\n",
            ),
        ];
        assert!(reservation.contains("pub struct UnenteredReservation"));
        assert!(
            !reservation.contains("fn new"),
            "the dormant reservation has no constructor"
        );
        for (name, mutated_body) in standalone {
            assert!(!mutated_body.contains("unsafe"));
            assert!(!mutated_body.contains("for<'s>"));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated standalone control directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, mutated_body).expect("standalone custody control");
            cases.pass(path);
        }
    });
}

#[test]
#[cfg(feature = "contract-fixtures")]
fn pentry_e2_loan_transfer_compile_contracts() {
    use std::fs;
    use std::path::PathBuf;

    // trybuild runs queued cases after its closure returns.
    let mutation_scratch = neomacs_test_env::TestScratchDir::new("contract-e2-transfer")
        .expect("create contract mutation scratch");

    super::trybuild_lock::with_cases(|cases| {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fail = [
            "transfer_heap_root_from_original_requires_unsafe.rs",
            "transfer_heap_root_not_clone.rs",
            "transfer_heap_root_not_copy.rs",
            "transfer_heap_root_not_send.rs",
            "transfer_heap_root_not_sync.rs",
            "transfer_prepared_prepare_detached_requires_unsafe.rs",
            "transfer_prepared_not_clone.rs",
            "transfer_prepared_not_copy.rs",
            "transfer_prepared_not_sync.rs",
            "transfer_pending_has_no_constructor.rs",
            "transfer_pending_not_clone.rs",
            "transfer_pending_not_copy.rs",
            "transfer_pending_not_send.rs",
            "transfer_pending_not_sync.rs",
            "transfer_returned_has_no_constructor.rs",
            "transfer_returned_not_clone.rs",
            "transfer_returned_not_copy.rs",
            "transfer_returned_not_sync.rs",
            "transfer_restored_has_no_constructor.rs",
            "transfer_restored_into_source_parts_requires_unsafe.rs",
            "transfer_restored_not_clone.rs",
            "transfer_restored_not_copy.rs",
            "transfer_restored_not_send.rs",
            "transfer_restored_not_sync.rs",
            "transfer_observations_detached_has_no_constructor.rs",
            "transfer_observations_detached_not_clone.rs",
            "transfer_observations_detached_not_copy.rs",
            "transfer_observations_detached_not_send.rs",
            "transfer_observations_detached_not_sync.rs",
            "transfer_observation_guard_has_no_constructor.rs",
            "transfer_observation_guard_install_requires_unsafe.rs",
            "transfer_observation_guard_not_clone.rs",
            "transfer_observation_guard_not_copy.rs",
            "transfer_observation_guard_not_send.rs",
            "transfer_observation_guard_not_sync.rs",
        ];
        for name in fail {
            cases.compile_fail(manifest.join("tests/pentry_e2_loan_ui").join(name));
        }
        cases.pass("tests/pentry_e2_loan_pass/transfer_prepared_is_send.rs");
        cases.pass("tests/pentry_e2_loan_pass/transfer_returned_is_send.rs");

        let bounds =
            fs::read_to_string(manifest.join("tests/pentry_e2_loan_ui/support/loan_bounds.rs"))
                .expect("loan bound helper");
        let product = fs::read_to_string(
            manifest.join("../neovm-value/src/tagged/gc/facade_mark/heap_transfer.rs"),
        )
        .expect("heap transfer");
        assert_eq!(
            product.matches("pub unsafe fn new(").count(),
            0,
            "heap transfer must not add a `new` constructor"
        );
        let output = mutation_scratch.path();
        let bound_mutations = [
            (
                "transfer_heap_root_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_heap_root_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_heap_root_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "transfer_heap_root_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_prepared_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_prepared_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_prepared_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_pending_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_pending_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_pending_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "transfer_pending_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_returned_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_returned_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_returned_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_restored_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_restored_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_restored_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "transfer_restored_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_observations_detached_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_observations_detached_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_observations_detached_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "transfer_observations_detached_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "transfer_observation_guard_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "transfer_observation_guard_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "transfer_observation_guard_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "transfer_observation_guard_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
        ];
        for (name, before, after) in bound_mutations {
            assert_eq!(bounds.matches(before).count(), 1, "one bound for {name}");
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated mutation directory");
            fs::write(
                directory.join("loan_bounds.rs"),
                bounds.replacen(before, after, 1),
            )
            .expect("mutated bound helper");
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("negative fixture body");
            let fixture = fixture.replace("support/loan_bounds.rs", "loan_bounds.rs");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture).expect("negative body against the mutated bound");
            cases.pass(path);
        }

        let constructor_mutations = [
            (
                "transfer_heap_root_from_original_requires_unsafe",
                "pub unsafe fn from_original(",
                "struct HeapRootDesignator(*mut ());\n\
             impl HeapRootDesignator {\n    \
             pub fn from_original(root: *mut ()) -> Self { Self(root) }\n}\n\
             fn main() { let _root = HeapRootDesignator::from_original(std::ptr::null_mut()); }\n",
            ),
            (
                "transfer_prepared_prepare_detached_requires_unsafe",
                "pub unsafe fn prepare_detached<'heap>(",
                "struct PreparedHeapTransfer;\n\
             impl PreparedHeapTransfer {\n    \
             pub fn prepare_detached() -> Self { Self }\n}\n\
             fn main() { let _transfer = PreparedHeapTransfer::prepare_detached(); }\n",
            ),
            (
                "transfer_restored_into_source_parts_requires_unsafe",
                "pub unsafe fn into_source_parts(",
                "struct RestoredHeapBacking;\n\
             impl RestoredHeapBacking {\n    \
             pub fn into_source_parts(self) -> Self { self }\n}\n\
             fn main() { let _parts = RestoredHeapBacking.into_source_parts(); }\n",
            ),
            (
                "transfer_pending_has_no_constructor",
                "pub struct PendingHeapReturn {",
                "struct PendingHeapReturn;\n\
             impl PendingHeapReturn {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _pending = PendingHeapReturn::new(); }\n",
            ),
            (
                "transfer_returned_has_no_constructor",
                "pub struct ReturnedHeapTransfer {",
                "struct ReturnedHeapTransfer;\n\
             impl ReturnedHeapTransfer {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _returned = ReturnedHeapTransfer::new(); }\n",
            ),
            (
                "transfer_restored_has_no_constructor",
                "pub struct RestoredHeapBacking {",
                "struct RestoredHeapBacking;\n\
             impl RestoredHeapBacking {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _restored = RestoredHeapBacking::new(); }\n",
            ),
        ];
        for (name, before, mutated_body) in constructor_mutations {
            assert!(
                product.contains(before),
                "constructor source for {name} must contain {before}"
            );
            assert!(!before.contains('\n'));
            assert!(
                !mutated_body.contains("unsafe"),
                "mutation must drop unsafe for {name}"
            );
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated constructor mutation directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, mutated_body).expect("safe copy of the constructor call");
            cases.pass(path);
        }

        // The observation receipt and the placeholder guard live outside
        // heap_transfer.rs. Their needles are checked against the file that
        // defines the type.
        let detachment = fs::read_to_string(
            manifest.join("../neovm-value/src/tagged/collection_reads/store_state/detachment.rs"),
        )
        .expect("observation detachment");
        let reads =
            fs::read_to_string(manifest.join("../neovm-value/src/tagged/collection_reads.rs"))
                .expect("collection reads");
        let observation_constructors = [
            (
                "transfer_observations_detached_has_no_constructor",
                "pub struct SourceObservationsDetached {",
                detachment.as_str(),
                "struct SourceObservationsDetached;\n\
             impl SourceObservationsDetached {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _receipt = SourceObservationsDetached::new(); }\n",
            ),
            (
                "transfer_observation_guard_has_no_constructor",
                "pub struct ObservationPlaceholderGuard {",
                reads.as_str(),
                "struct ObservationPlaceholderGuard;\n\
             impl ObservationPlaceholderGuard {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _guard = ObservationPlaceholderGuard::new(); }\n",
            ),
            (
                "transfer_observation_guard_install_requires_unsafe",
                "pub unsafe fn install()",
                reads.as_str(),
                "struct ObservationPlaceholderGuard;\n\
             impl ObservationPlaceholderGuard {\n    \
             pub fn install() -> Self { Self }\n}\n\
             fn main() { let _guard = ObservationPlaceholderGuard::install(); }\n",
            ),
        ];
        for (name, before, source, mutated_body) in observation_constructors {
            assert!(
                source.contains(before),
                "constructor source for {name} must contain {before}"
            );
            assert!(!before.contains('\n'));
            assert!(
                !mutated_body.contains("unsafe"),
                "mutation must drop unsafe for {name}"
            );
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated constructor mutation directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, mutated_body).expect("safe copy of the constructor call");
            cases.pass(path);
        }
    });
}

#[test]
#[cfg(feature = "contract-fixtures")]
fn pentry_e2_receipt_compile_contracts() {
    use std::fs;
    use std::path::PathBuf;

    // trybuild runs queued cases after its closure returns.
    let mutation_scratch = neomacs_test_env::TestScratchDir::new("contract-e2-receipt")
        .expect("create contract mutation scratch");

    super::trybuild_lock::with_cases(|cases| {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fail = [
            "receipt_detached_registry_detach_requires_unsafe.rs",
            "receipt_detached_registry_has_no_constructor.rs",
            "receipt_detached_registry_not_clone.rs",
            "receipt_detached_registry_not_copy.rs",
            "receipt_detached_registry_not_send.rs",
            "receipt_detached_registry_not_sync.rs",
            "receipt_detach_failure_has_no_constructor.rs",
            "receipt_restore_failure_has_no_constructor.rs",
            "receipt_quit_detach_requires_unsafe.rs",
            "receipt_quit_activation_has_no_constructor.rs",
            "receipt_quit_activation_not_clone.rs",
            "receipt_quit_activation_not_copy.rs",
            "receipt_quit_activation_not_send.rs",
            "receipt_quit_activation_not_sync.rs",
            "receipt_quit_restore_failure_has_no_constructor.rs",
            "receipt_prepared_cache_has_no_constructor.rs",
            "receipt_prepared_cache_not_clone.rs",
            "receipt_prepared_cache_not_copy.rs",
            "receipt_prepared_cache_not_send.rs",
            "receipt_prepared_cache_not_sync.rs",
            "receipt_integer_width_is_private.rs",
            "receipt_in_flight_is_private.rs",
            "receipt_source_shell_in_flight_detach_requires_unsafe.rs",
            "receipt_source_shell_in_flight_has_no_constructor.rs",
            "receipt_source_shell_in_flight_not_clone.rs",
            "receipt_source_shell_in_flight_not_copy.rs",
            "receipt_source_shell_in_flight_not_send.rs",
            "receipt_source_shell_in_flight_not_sync.rs",
            "receipt_source_shell_in_flight_refusal_has_no_constructor.rs",
            "receipt_source_shell_in_flight_refusal_not_clone.rs",
            "receipt_source_shell_in_flight_refusal_not_copy.rs",
            "receipt_source_shell_in_flight_refusal_not_send.rs",
            "receipt_source_shell_in_flight_refusal_not_sync.rs",
        ];
        for name in fail {
            cases.compile_fail(manifest.join("tests/pentry_e2_loan_ui").join(name));
        }

        let bounds =
            fs::read_to_string(manifest.join("tests/pentry_e2_loan_ui/support/loan_bounds.rs"))
                .expect("loan bound helper");
        let detachment =
            fs::read_to_string(manifest.join("../neovm-value/src/heap_registry/detachment.rs"))
                .expect("registry detachment");
        let quit = fs::read_to_string(manifest.join("../neovm-value/src/quit/quit_detach.rs"))
            .expect("quit detachment");
        let retirement = fs::read_to_string(
            manifest.join("../neovm-value/src/heap_registry/text_retirement.rs"),
        )
        .expect("text retirement");
        let integer_width = fs::read_to_string(
            manifest
                .join("../neovm-eval/src/emacs_core/lisp/native/builtins/arithmetic/activation.rs"),
        )
        .expect("integer-width activation");
        let in_flight =
            fs::read_to_string(manifest.join("../neovm-value/src/error/registry_detach.rs"))
                .expect("in-flight detachment");
        assert_eq!(
            detachment.matches("pub unsafe fn detach(").count(),
            1,
            "generic detach stays one unsafe constructor"
        );
        assert_eq!(
            quit.matches("pub unsafe fn detach_quit_activation(")
                .count(),
            1,
            "quit detach stays one unsafe constructor"
        );
        assert_eq!(
            in_flight
                .matches("pub unsafe fn detach_source_shell_in_flight(")
                .count(),
            1,
            "source-shell in-flight detach stays one unsafe constructor"
        );
        let output = mutation_scratch.path();
        let bound_mutations = [
            (
                "receipt_detached_registry_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "receipt_detached_registry_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "receipt_detached_registry_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "receipt_detached_registry_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "receipt_quit_activation_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "receipt_quit_activation_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "receipt_quit_activation_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "receipt_quit_activation_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "receipt_prepared_cache_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "receipt_prepared_cache_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "receipt_prepared_cache_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "receipt_prepared_cache_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "receipt_source_shell_in_flight_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "receipt_source_shell_in_flight_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "receipt_source_shell_in_flight_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "receipt_source_shell_in_flight_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
            (
                "receipt_source_shell_in_flight_refusal_not_clone",
                "impl<T: Clone> RequireClone<T> {",
                "impl<T> RequireClone<T> {",
            ),
            (
                "receipt_source_shell_in_flight_refusal_not_copy",
                "impl<T: Copy> RequireCopy<T> {",
                "impl<T> RequireCopy<T> {",
            ),
            (
                "receipt_source_shell_in_flight_refusal_not_send",
                "impl<T: Send> RequireSend<T> {",
                "impl<T> RequireSend<T> {",
            ),
            (
                "receipt_source_shell_in_flight_refusal_not_sync",
                "impl<T: Sync> RequireSync<T> {",
                "impl<T> RequireSync<T> {",
            ),
        ];
        for (name, before, after) in bound_mutations {
            assert_eq!(bounds.matches(before).count(), 1, "one bound for {name}");
            assert!(!before.contains('\n') && !after.contains('\n'));
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated mutation directory");
            fs::write(
                directory.join("loan_bounds.rs"),
                bounds.replacen(before, after, 1),
            )
            .expect("mutated bound helper");
            let fixture =
                fs::read_to_string(manifest.join(format!("tests/pentry_e2_loan_ui/{name}.rs")))
                    .expect("negative fixture body");
            let fixture = fixture.replace("support/loan_bounds.rs", "loan_bounds.rs");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, fixture).expect("negative body against the mutated bound");
            cases.pass(path);
        }

        let constructor_mutations = [
            (
                &detachment,
                "receipt_detached_registry_detach_requires_unsafe",
                "pub unsafe fn detach(",
                "struct HeapRegistrySlot;\n\
             struct DetachedRegistry;\n\
             impl HeapRegistrySlot {\n    \
             pub fn detach(&self) -> DetachedRegistry { DetachedRegistry }\n}\n\
             fn main() { let _receipt = HeapRegistrySlot.detach(); }\n",
            ),
            (
                &detachment,
                "receipt_detached_registry_has_no_constructor",
                "pub struct DetachedRegistry<T> {",
                "struct DetachedRegistry;\n\
             impl DetachedRegistry {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _receipt = DetachedRegistry::new(); }\n",
            ),
            (
                &detachment,
                "receipt_detach_failure_has_no_constructor",
                "pub struct RegistryDetachFailure<T> {",
                "struct RegistryDetachFailure;\n\
             impl RegistryDetachFailure {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _failure = RegistryDetachFailure::new(); }\n",
            ),
            (
                &detachment,
                "receipt_restore_failure_has_no_constructor",
                "pub struct RegistryRestoreFailure<T> {",
                "struct RegistryRestoreFailure;\n\
             impl RegistryRestoreFailure {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _failure = RegistryRestoreFailure::new(); }\n",
            ),
            (
                &quit,
                "receipt_quit_detach_requires_unsafe",
                "pub unsafe fn detach_quit_activation(",
                "struct QuitRequest;\n\
             struct DetachedQuitActivation;\n\
             fn detach_quit_activation(_expected: &QuitRequest) -> DetachedQuitActivation {\n    \
             DetachedQuitActivation\n}\n\
             fn main() {\n    \
             let request = QuitRequest;\n    \
             let _receipt = detach_quit_activation(&request);\n}\n",
            ),
            (
                &quit,
                "receipt_quit_activation_has_no_constructor",
                "pub struct DetachedQuitActivation {",
                "struct DetachedQuitActivation;\n\
             impl DetachedQuitActivation {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _receipt = DetachedQuitActivation::new(); }\n",
            ),
            (
                &quit,
                "receipt_quit_restore_failure_has_no_constructor",
                "pub struct QuitRestoreFailure {",
                "struct QuitRestoreFailure;\n\
             impl QuitRestoreFailure {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _failure = QuitRestoreFailure::new(); }\n",
            ),
            (
                &retirement,
                "receipt_prepared_cache_has_no_constructor",
                "pub struct PreparedValueCacheRetirement<'a> {",
                "struct PreparedValueCacheRetirement;\n\
             impl PreparedValueCacheRetirement {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _prepared = PreparedValueCacheRetirement::new(); }\n",
            ),
            (
                &integer_width,
                "receipt_integer_width_is_private",
                "pub(crate) struct DetachedIntegerWidthActivation {",
                "pub struct DetachedIntegerWidthActivation;\n\
             fn main() { let _receipt = DetachedIntegerWidthActivation; }\n",
            ),
            (
                &in_flight,
                "receipt_in_flight_is_private",
                "pub(crate) struct DetachedInFlightRegistry {",
                "pub struct DetachedInFlightRegistry;\n\
             fn main() { let _receipt = DetachedInFlightRegistry; }\n",
            ),
            (
                &in_flight,
                "receipt_source_shell_in_flight_detach_requires_unsafe",
                "pub unsafe fn detach_source_shell_in_flight(",
                "struct InFlightRegistryHandle;\n\
             struct SourceShellInFlightReceipt;\n\
             fn detach_source_shell_in_flight(\
             _expected: &InFlightRegistryHandle,\
             ) -> SourceShellInFlightReceipt {\n    \
             SourceShellInFlightReceipt\n}\n\
             fn main() {\n    \
             let handle = InFlightRegistryHandle;\n    \
             let _receipt = detach_source_shell_in_flight(&handle);\n}\n",
            ),
            (
                &in_flight,
                "receipt_source_shell_in_flight_has_no_constructor",
                "pub struct SourceShellInFlightReceipt {",
                "struct SourceShellInFlightReceipt;\n\
             impl SourceShellInFlightReceipt {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _receipt = SourceShellInFlightReceipt::new(); }\n",
            ),
            (
                &in_flight,
                "receipt_source_shell_in_flight_refusal_has_no_constructor",
                "pub struct SourceShellInFlightRefusal {",
                "struct SourceShellInFlightRefusal;\n\
             impl SourceShellInFlightRefusal {\n    \
             pub fn new() -> Self { Self }\n}\n\
             fn main() { let _refusal = SourceShellInFlightRefusal::new(); }\n",
            ),
        ];
        for (product, name, before, mutated_body) in constructor_mutations {
            assert!(
                product.contains(before),
                "constructor source for {name} must contain {before}"
            );
            assert!(!before.contains('\n'));
            assert!(
                !mutated_body.contains("unsafe"),
                "mutation must drop the seal for {name}"
            );
            let directory = output.join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            );
            fs::create_dir_all(&directory).expect("isolated constructor mutation directory");
            let path = directory.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{name}_mutation.rs"))
                    .expect("relative test fixture path"),
            );
            fs::write(&path, mutated_body).expect("seal dropped on a local stub");
            cases.pass(path);
        }
    });
}
