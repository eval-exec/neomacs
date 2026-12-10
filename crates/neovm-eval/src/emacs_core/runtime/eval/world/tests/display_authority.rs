//! R2 World slot rows: one typed `DisplayAuthority` install, an owned
//! short-borrow clone, a typed downcast, and Step 11 P3 M2 era-transition
//! observation-certificate release semantics (release only after the last
//! fallible preflight; `DisplayAuthorityBusy` transient; unreleased stray
//! certificate -> permanent `ObservationCertificatesHeld`).

use super::*;
use crate::emacs_core::eval::parallel_entry::live_admission::{
    LiveEraOpenError, LiveEraOpenFault, TeardownCertificateReleaseOutcome,
    set_era_open_fault_for_test,
};
use crate::emacs_core::eval::{Context, ThreadingMode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Debug, PartialEq)]
struct FakeAuthority(u32);

impl DisplayAuthority for FakeAuthority {
    fn release_observation_certificates(
        &self,
    ) -> Result<(), DisplayAuthorityCertificateReleaseError> {
        Ok(())
    }
}

struct CertAuthority {
    held: RefCell<Option<neovm_value::tagged::collection_reads::CollectionReads>>,
    busy: Cell<bool>,
    release_calls: Cell<usize>,
}

impl DisplayAuthority for CertAuthority {
    fn release_observation_certificates(
        &self,
    ) -> Result<(), DisplayAuthorityCertificateReleaseError> {
        self.release_calls.set(self.release_calls.get() + 1);
        if self.busy.get() {
            return Err(DisplayAuthorityCertificateReleaseError::EngineBusy);
        }
        *self.held.borrow_mut() = None;
        Ok(())
    }
}

#[test]
fn display_authority_is_installed_once_and_cloned_short() {
    let ctx = Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let first: Rc<dyn DisplayAuthority> = Rc::new(FakeAuthority(7));
    ctx.install_display_authority(first)
        .expect("the first install succeeds");

    let handle = ctx.display_authority().expect("the installed handle");
    let typed = handle
        .clone()
        .downcast::<FakeAuthority>()
        .expect("the typed authority");
    assert_eq!(*typed, FakeAuthority(7));

    // The accessor returns an owned clone; the World borrow is gone, so a
    // second lookup is independent and points at the same allocation.
    let again = ctx.display_authority().expect("a second short clone");
    assert!(Rc::ptr_eq(&handle, &again));

    assert!(matches!(
        ctx.install_display_authority(Rc::new(FakeAuthority(8))),
        Err(DisplayAuthorityError::AlreadyInstalled)
    ));
    // The failed second install did not replace the stored authority.
    assert_eq!(
        *ctx.display_authority()
            .unwrap()
            .downcast::<FakeAuthority>()
            .unwrap(),
        FakeAuthority(7)
    );
}

#[test]
fn display_authority_is_absent_before_install() {
    let ctx = Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    assert!(ctx.display_authority().is_none());
}

/// Step 11 P3 M2 regression:
/// 1. Earlier fallible preflights (`FailAfterSurrenderBeforeOpen`) do NOT
///    prematurely drop display or word-wrap certificates.
/// 2. A busy display authority returns distinct `DisplayAuthorityBusy`
///    (transient) without dropping buffer word-wrap caches.
/// 3. Once idle, era open releases both display + word-wrap certificates and
///    succeeds; teardown releases era-minted certificates too.
#[test]
fn era_open_and_teardown_release_display_authority_and_word_wrap_certificates() {
    use neovm_edit::emacs_core::word_wrap::{CachedWordWrapPolicy, WordWrapPolicy};
    use neovm_value::tagged::collection_reads;

    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let (_, display_cert) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::Layout, || ());
    let display_cert = display_cert.expect("canonical pre-era display certificate");
    let (_, wrap_cert) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::WordWrap, || ());
    let wrap_cert = wrap_cert.expect("canonical pre-era word-wrap certificate");

    let authority = Rc::new(CertAuthority {
        held: RefCell::new(Some(display_cert)),
        busy: Cell::new(false),
        release_calls: Cell::new(0),
    });
    let erased: Rc<dyn DisplayAuthority> = authority.clone();
    ctx.install_display_authority(erased)
        .expect("install typed display authority");

    let buf_id = ctx.edit.buffers.create_buffer("*p3-cert-buf*");
    ctx.edit
        .buffers
        .get(buf_id)
        .expect("live buffer")
        .store_word_wrap_policy_cache(Some(Rc::new(CachedWordWrapPolicy::new(
            1,
            1,
            wrap_cert,
            WordWrapPolicy::default(),
        ))));

    ctx.start_green_threads().expect("green runtime starts");

    // 1. An earlier fallible preflight fails BEFORE certificate release runs.
    set_era_open_fault_for_test(Some(LiveEraOpenFault::FailAfterSurrenderBeforeOpen));
    assert_eq!(
        ctx.ensure_live_parallel_era(),
        Err(LiveEraOpenError::InjectedFault)
    );
    assert_eq!(
        authority.release_calls.get(),
        0,
        "M2: fallible preflights before transfer must not drop display certificates"
    );
    assert!(authority.held.borrow().is_some());
    assert!(
        ctx.edit
            .buffers
            .get(buf_id)
            .expect("live buffer")
            .cached_word_wrap_policy()
            .is_some(),
        "M2: fallible preflights before transfer must not drop word-wrap caches"
    );

    // 2. A busy display authority returns distinct transient `DisplayAuthorityBusy`
    //    without discarding buffer word-wrap caches or bumping `function_epoch` (N4).
    let epoch_before_busy = ctx.obarray.function_epoch();
    authority.busy.set(true);
    assert_eq!(
        ctx.ensure_live_parallel_era(),
        Err(LiveEraOpenError::DisplayAuthorityBusy)
    );
    assert_eq!(
        ctx.obarray.function_epoch(),
        epoch_before_busy,
        "N4: DisplayAuthorityBusy retry must not bump function_epoch"
    );
    assert!(authority.held.borrow().is_some());
    assert!(
        ctx.edit
            .buffers
            .get(buf_id)
            .expect("live buffer")
            .cached_word_wrap_policy()
            .is_some(),
        "M2: DisplayAuthorityBusy must not drop word-wrap caches"
    );

    // 3. Once idle, era open releases both display + word-wrap certificates and succeeds.
    authority.busy.set(false);
    ctx.ensure_live_parallel_era()
        .expect("era open must release display + word-wrap certificates and succeed");
    assert!(
        authority.held.borrow().is_none(),
        "display authority certificate must be released before era transfer"
    );
    assert!(
        ctx.edit
            .buffers
            .get(buf_id)
            .expect("live buffer")
            .cached_word_wrap_policy()
            .is_none(),
        "buffer word-wrap certificate must be released before era transfer"
    );

    // Re-populate an era-minted certificate to prove teardown releases it too.
    let (_, era_cert) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::Layout, || ());
    *authority.held.borrow_mut() = era_cert;
    ctx.green_teardown();
    assert!(
        authority.held.borrow().is_none(),
        "teardown must release era-minted display authority certificates"
    );
}

/// Step 11 P3 M2 regression: if an unlisted holder still retains a live
/// `CollectionReads` certificate after releasing all known holders,
/// `ensure_live_parallel_era` returns the distinct permanent error
/// `ObservationCertificatesHeld` (never generic transient `TransferFailed`).
#[test]
fn era_open_with_unreleased_stray_certificate_returns_distinct_permanent_error() {
    use neovm_value::tagged::collection_reads;

    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let (_, stray_cert) = collection_reads::capture(|| ());
    let stray_cert = stray_cert.expect("canonical stray certificate");

    ctx.start_green_threads().expect("green runtime starts");
    assert_eq!(
        ctx.ensure_live_parallel_era(),
        Err(LiveEraOpenError::ObservationCertificatesHeld),
        "M2: unreleased stray CollectionReads must return distinct ObservationCertificatesHeld"
    );
    drop(stray_cert);
    ctx.ensure_live_parallel_era()
        .expect("after dropping stray certificate, era open succeeds");
    ctx.green_teardown();
}

/// Step 11 P3 r3 N1 regression: a buffer with a populated `CachedWordWrapPolicy`
/// (which holds a `CollectionReads` certificate, as produced by category-based
/// word-wrap) that is killed via `kill-buffer` moves into `dead_buffers`.
/// `kill-buffer` must clear `word_wrap_policy_cache` at kill time so neither
/// `ensure_live_parallel_era` (era open) nor `green_teardown` (era close) sees
/// a leaked `CollectionReads` certificate from a killed buffer.
#[test]
fn era_open_and_teardown_admit_after_killing_category_word_wrapped_buffer() {
    use neovm_edit::emacs_core::word_wrap::{CachedWordWrapPolicy, WordWrapPolicy};
    use neovm_value::tagged::collection_reads;

    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.start_green_threads().expect("green runtime starts");

    // 1. Pre-era: create a buffer, populate its word-wrap policy cache with a
    //    live `CollectionReads` certificate, kill it (`dead_buffers`), then
    //    open a parallel era -> MUST be admitted (not ObservationCertificatesHeld).
    let buf_id = ctx.edit.buffers.create_buffer("*p3-n1-killed-pre-era*");
    let (_, pre_reads) = collection_reads::capture(|| ());
    let pre_policy = Rc::new(CachedWordWrapPolicy::new(
        1,
        1,
        pre_reads.expect("canonical pre-era CollectionReads"),
        WordWrapPolicy::default(),
    ));
    ctx.edit
        .buffers
        .get(buf_id)
        .expect("live buffer")
        .store_word_wrap_policy_cache(Some(pre_policy));
    assert!(
        ctx.edit.buffers.kill_buffer(buf_id),
        "buffer must move to dead_buffers"
    );
    ctx.ensure_live_parallel_era()
        .expect("N1: killed category word-wrapped buffer must not block parallel era open");

    // 2. In-era: create a second buffer, populate its word-wrap policy cache
    //    with an era-minted `CollectionReads` certificate, kill it, and tear
    //    down the parallel era -> `keeper era finished cleanly` must succeed.
    let era_buf_id = ctx.edit.buffers.create_buffer("*p3-n1-killed-in-era*");
    let (_, era_reads) = collection_reads::capture(|| ());
    let era_policy = Rc::new(CachedWordWrapPolicy::new(
        1,
        1,
        era_reads.expect("canonical era CollectionReads"),
        WordWrapPolicy::default(),
    ));
    ctx.edit
        .buffers
        .get(era_buf_id)
        .expect("live in-era buffer")
        .store_word_wrap_policy_cache(Some(era_policy));
    assert!(
        ctx.edit.buffers.kill_buffer(era_buf_id),
        "in-era buffer must move to dead_buffers"
    );
    ctx.green_teardown();
}

/// Step 11 P3 r3 N3 / L3 regression:
/// 1. `release_observation_certificates_for_era_teardown()` returns
///    `TeardownCertificateReleaseOutcome::DisplayAuthorityBusy(EngineBusy)` and
///    still clears buffer word-wrap caches when the display authority is busy.
/// 2. Real `green_teardown()` with a live opt-in parallel participant AND an
///    era-minted `CollectionReads` certificate held by BOTH the display
///    authority and a buffer word-wrap cache waits for the participant to exit,
///    releases both certificates cleanly, and finishes the keeper era without
///    `LiveCertificates`.
#[test]
fn teardown_certificate_release_reports_busy_helper_and_releases_real_cert_after_participant_exit()
{
    use neovm_edit::emacs_core::word_wrap::{CachedWordWrapPolicy, WordWrapPolicy};
    use neovm_value::tagged::collection_reads;

    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let authority = Rc::new(CertAuthority {
        held: RefCell::new(None),
        busy: Cell::new(false),
        release_calls: Cell::new(0),
    });
    let erased: Rc<dyn DisplayAuthority> = authority.clone();
    ctx.install_display_authority(erased)
        .expect("install typed display authority");

    ctx.start_green_threads().expect("green runtime starts");
    ctx.ensure_live_parallel_era().expect("era open succeeds");

    // 1. Direct helper check under busy authority: returns typed
    //    `DisplayAuthorityBusy(EngineBusy)` while still clearing buffer caches.
    let buf_id = ctx.edit.buffers.create_buffer("*p3-n3-busy-teardown*");
    let (_, era_reads) = collection_reads::capture(|| ());
    ctx.edit
        .buffers
        .get(buf_id)
        .expect("live buffer")
        .store_word_wrap_policy_cache(Some(Rc::new(CachedWordWrapPolicy::new(
            1,
            1,
            era_reads.expect("canonical era CollectionReads"),
            WordWrapPolicy::default(),
        ))));
    authority.busy.set(true);
    assert_eq!(
        ctx.release_observation_certificates_for_era_teardown(),
        TeardownCertificateReleaseOutcome::DisplayAuthorityBusy(
            DisplayAuthorityCertificateReleaseError::EngineBusy
        )
    );
    assert!(
        ctx.edit
            .buffers
            .get(buf_id)
            .expect("live buffer")
            .cached_word_wrap_policy()
            .is_none(),
        "N3: teardown helper must clear word-wrap caches even when display authority is busy"
    );

    // 2. Real participant + real era-minted certificate held by BOTH display
    //    authority and buffer cache: `green_teardown()` wakes the parked
    //    parallel participant, waits for it to exit, releases both
    //    certificates, and closes the keeper era cleanly.
    authority.busy.set(false);
    let _ = ctx
        .eval_str(
            "(progn
               (setq p3-l3-m (make-mutex)
                     p3-l3-cv (make-condition-variable p3-l3-m)
                     p3-l3-ready nil
                     p3-l3-worker
                     (neomacs-make-parallel-thread
                       (lambda ()
                         (mutex-lock p3-l3-m)
                         (setq p3-l3-ready t)
                         (condition-wait p3-l3-cv)
                         (mutex-unlock p3-l3-m))
                       \"p3-l3-teardown\"))
               (while (and (null p3-l3-ready) (thread-live-p p3-l3-worker))
                 (thread-yield))
               p3-l3-ready)",
        )
        .expect("spawn parked opt-in parallel participant");
    assert_eq!(
        ctx.green_control().live_parallel_participant_count(),
        1,
        "L3: parallel participant must be live when teardown begins"
    );

    let (_, authority_era_reads) = collection_reads::capture(|| ());
    *authority.held.borrow_mut() =
        Some(authority_era_reads.expect("canonical era CollectionReads"));
    let (_, buf_era_reads) = collection_reads::capture(|| ());
    ctx.edit
        .buffers
        .get(buf_id)
        .expect("live buffer")
        .store_word_wrap_policy_cache(Some(Rc::new(CachedWordWrapPolicy::new(
            1,
            1,
            buf_era_reads.expect("canonical era CollectionReads"),
            WordWrapPolicy::default(),
        ))));
    let calls_before = authority.release_calls.get();
    ctx.green_teardown();
    assert_eq!(
        authority.release_calls.get(),
        calls_before + 1,
        "N3/L3: green_teardown must invoke display authority release once after participants exit"
    );
    assert!(
        authority.held.borrow().is_none(),
        "L3: green_teardown must release the display authority's era-minted certificate"
    );
    assert!(
        ctx.edit
            .buffers
            .get(buf_id)
            .expect("live buffer")
            .cached_word_wrap_policy()
            .is_none(),
        "N3/L3: green_teardown must clear word-wrap caches"
    );
}

#[test]
#[should_panic(expected = "display authority remained busy")]
fn teardown_invariant_panics_naming_display_authority_when_busy() {
    crate::emacs_core::eval::parallel_entry::live_admission::assert_teardown_certificates_released(
        TeardownCertificateReleaseOutcome::DisplayAuthorityBusy(
            DisplayAuthorityCertificateReleaseError::EngineBusy,
        ),
    );
}
