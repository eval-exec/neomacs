//! Peer 5719: unlinked display fontsets have the exact empty generation.

use super::Context;
use crate::platform_surface::{PlatformSurface, test_override};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn fontset_generation_matches_the_empty_registry_snapshot() {
    let _context = Context::new(crate::test_utils::unit_runtime());
    let generation = super::display_query_hooks::fontset_generation();
    let snapshot = super::lifecycle::fontset_registry_snapshot();
    assert_eq!(generation, snapshot.generation);
    assert_eq!(generation, 0);
}

#[test]
fn fontset_subrs_still_refuse_without_the_display_layer() {
    for (form, marker) in [
        (
            r#"(new-fontset "fontset-absent" nil)"#,
            "ABSENT-LAYER core::new-fontset",
        ),
        (
            "(set-fontset-font t nil nil)",
            "ABSENT-LAYER core::set-fontset-font",
        ),
        ("(fontset-font t 65)", "ABSENT-LAYER core::fontset-font"),
        (
            r#"(query-fontset "fontset-absent")"#,
            "ABSENT-LAYER core::query-fontset",
        ),
    ] {
        let mut context = Context::new(crate::test_utils::unit_runtime());
        let error = catch_unwind(AssertUnwindSafe(|| context.eval_str(form)))
            .expect_err("fontset behavior must remain ABSENT");
        let message = error
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| error.downcast_ref::<&str>().copied())
            .expect("ABSENT panic has text");
        assert!(message.contains(marker), "{form}: {message}");
    }
}

#[test]
fn unchanged_unit_runtime_redisplay_signatures_compare_equal() {
    let context = Context::new(crate::test_utils::unit_runtime());
    let first = context.redisplay_signature();
    let second = context.redisplay_signature();
    assert_eq!(first.fontset_generation, 0);
    assert_eq!(first, second);
}

#[test]
fn platform_policy_variable_changes_invalidate_redisplay_signature() {
    // Regression for #1665 / #1668: settings-only changes (for example from a
    // timer or process filter while idle) must change `RedisplaySignature` so
    // `Context::redisplay` publishes the updated NS settings / scroll policy.
    {
        let _surface = test_override::install(PlatformSurface::Ns);
        let mut context = Context::new(crate::test_utils::unit_runtime());
        context
            .eval_str(
                "(progn
                   (defvar ns-use-native-fullscreen t)
                   (defvar ns-auto-hide-menu-bar nil)
                   (defvar ns-click-through t)
                   (defvar ns-antialias-text t)
                   (defvar ns-use-mwheel-momentum t)
                   (defvar ns-use-mwheel-acceleration t)
                   (defvar ns-scroll-event-delta-factor 1.0))",
            )
            .expect("define NS policy vars");
        for form in [
            "(setq ns-use-native-fullscreen nil)",
            "(setq ns-auto-hide-menu-bar t)",
            "(setq ns-click-through nil)",
            "(setq ns-antialias-text nil)",
            "(setq ns-use-mwheel-momentum nil)",
            "(setq ns-use-mwheel-acceleration nil)",
            "(setq ns-scroll-event-delta-factor 2.000000000001818)",
            "(setq ns-scroll-event-delta-factor 2.5)",
        ] {
            let before = context.redisplay_signature();
            context.eval_str(form).expect("update NS policy var");
            let after = context.redisplay_signature();
            assert_ne!(
                before, after,
                "NS policy mutation {form} must change RedisplaySignature"
            );
            assert!(
                before
                    .moved_fields(&after)
                    .iter()
                    .any(|f| f == "platform_policy"),
                "NS policy mutation {form} must report platform_policy diff"
            );
        }
    }

    {
        let _surface = test_override::install(PlatformSurface::X11);
        let mut context = Context::new(crate::test_utils::unit_runtime());
        let before = context.redisplay_signature();
        context
            .eval_str("(setq x-scroll-event-delta-factor 0.5)")
            .expect("update x-scroll-event-delta-factor");
        let after = context.redisplay_signature();
        assert_ne!(
            before, after,
            "x-scroll-event-delta-factor mutation must change RedisplaySignature"
        );
    }
}
