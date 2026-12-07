use super::{
    InvalidPresentationTarget, NativeVideoBuildProfile, NativeVideoFrameRate,
    NativeVideoMediaMetadata, NativeVideoPresentationTarget,
};
use crate::Frontend;

#[test]
fn presentation_target_preserves_non_zero_gui_dimensions() {
    let target = NativeVideoPresentationTarget::from_frontend(Frontend::Gui {
        width: 1920,
        height: 1080,
    })
    .expect("valid GUI presentation target");

    assert_eq!(target.width(), 1920);
    assert_eq!(target.height(), 1080);
}

#[test]
fn native_video_acceptance_requires_shipping_profiles_without_relabeling_history() {
    for (profile, expected) in [
        ("release", NativeVideoBuildProfile::Release),
        ("release-pgo", NativeVideoBuildProfile::ReleasePgo),
    ] {
        for epoch in [2, 3, 17, u64::MAX] {
            let version = format!(
                "Neomacs 0.0.21\nBuild: {profile} (profile-epoch {epoch}) for x86_64-unknown-linux-gnu with rustc 1.96.1"
            );
            assert_eq!(
                NativeVideoBuildProfile::from_version(&version),
                Ok(expected.clone()),
                "{profile} epoch {epoch}"
            );
        }
    }
    // Existing artifacts retain their historical identity when read or written.
    assert_eq!(
        serde_json::from_str::<NativeVideoBuildProfile>(r#""release-pgo""#).unwrap(),
        NativeVideoBuildProfile::ReleasePgo
    );
    assert_eq!(
        serde_json::to_string(&NativeVideoBuildProfile::DistPgo).unwrap(),
        r#""dist-pgo""#
    );
}

#[test]
fn native_video_rejects_pre_epoch_shipping_names_with_changed_release_meaning() {
    for profile in ["release", "release-pgo"] {
        for suffix in ["", " (profile-epoch 0)", " (profile-epoch 1)"] {
            let version = format!(
                "Neomacs 0.0.21\nBuild: {profile}{suffix} for x86_64-unknown-linux-gnu with rustc 1.96.1"
            );
            let error = NativeVideoBuildProfile::from_version(&version)
                .expect_err("old or absent epoch must not acquire the new shipping meaning");
            assert!(error.contains("profile-epoch 2 or later"), "{error}");
            assert!(error.contains("fast development profile"), "{error}");
        }
    }
}

#[test]
fn native_video_rejects_missing_or_malformed_profile_epochs() {
    for version in [
        "Neomacs 0.0.21",
        "Build: release",
        "Build: release (profile-epoch) for target",
        "Build: release (profile-epoch unknown) for target",
        "Build: release (profile-epoch ) for target",
        "Build: release (profile-epoch +2) for target",
        "Build: release (profile-epoch -1) for target",
        "Build: release (profile-epoch 2.0) for target",
        "Build: release (profile-epoch 2 3) for target",
        "Build: release (profile-epoch 18446744073709551616) for target",
        "Build: release (profile-epoch 2)",
        "Build: release (profile-epoch 2) for ",
    ] {
        assert!(
            NativeVideoBuildProfile::from_version(version).is_err(),
            "malformed metadata must not default to the current epoch: {version:?}"
        );
    }
}

#[test]
fn native_video_epoch_does_not_admit_fast_or_diagnostic_profiles() {
    for profile in [
        "debug",
        "release-fast",
        "profiling",
        "dist",
        "dist-pgo",
        "release-pgo-profiling",
        "custom",
    ] {
        let version = format!(
            "Neomacs 0.0.21\nBuild: {profile} (profile-epoch 2) for x86_64-unknown-linux-gnu with rustc 1.96.1"
        );
        let error = NativeVideoBuildProfile::from_version(&version)
            .expect_err("a current epoch does not make a development profile shipping");
        assert!(error.contains("shipping release or release-pgo"), "{error}");
    }
}

#[test]
fn media_contract_accepts_both_sixty_and_ntsc_sixty() {
    let metadata = |frame_rate| NativeVideoMediaMetadata {
        width_pixels: 3840,
        height_pixels: 2160,
        frame_rate,
        codec_caps: "video/x-h264".to_owned(),
    };

    assert!(
        metadata(NativeVideoFrameRate {
            numerator: 60,
            denominator: 1,
        })
        .validate_4k60()
        .is_ok()
    );
    assert!(
        metadata(NativeVideoFrameRate {
            numerator: 60_000,
            denominator: 1_001,
        })
        .validate_4k60()
        .is_ok()
    );
    assert!(
        metadata(NativeVideoFrameRate {
            numerator: 30,
            denominator: 1,
        })
        .validate_4k60()
        .is_err()
    );
    assert!(
        metadata(NativeVideoFrameRate {
            numerator: 120,
            denominator: 1,
        })
        .validate_4k60()
        .is_err()
    );
    let mut low_resolution = metadata(NativeVideoFrameRate {
        numerator: 60,
        denominator: 1,
    });
    low_resolution.width_pixels = 1920;
    assert!(low_resolution.validate_4k60().is_err());
}

#[test]
fn presentation_target_rejects_an_unrepresentable_size() {
    assert_eq!(
        NativeVideoPresentationTarget::from_frontend(Frontend::Gui {
            width: 0,
            height: 1080,
        }),
        Err(InvalidPresentationTarget::ZeroWidth)
    );
    assert_eq!(
        NativeVideoPresentationTarget::from_frontend(Frontend::Gui {
            width: 1920,
            height: 0,
        }),
        Err(InvalidPresentationTarget::ZeroHeight)
    );
    assert_eq!(
        NativeVideoPresentationTarget::from_frontend(Frontend::Batch),
        Err(InvalidPresentationTarget::NotGui)
    );
}

#[test]
fn persisted_media_identity_rejects_unknown_fields() {
    let json = r#"{
        "width_pixels": 3840,
        "height_pixels": 2160,
        "frame_rate": { "numerator": 60, "denominator": 1 },
        "codec_caps": "video/x-h264",
        "future_semantic_field": true
    }"#;

    let error = serde_json::from_str::<NativeVideoMediaMetadata>(json)
        .expect_err("unknown identity fields must fail closed");
    assert!(error.to_string().contains("unknown field"));
}

#[test]
fn native_video_refuses_generation_even_with_shipping_profile_and_current_epoch() {
    for profile in ["release", "release-pgo"] {
        let version = format!(
            "Neomacs 0.0.21\nBuild: {profile} (profile-epoch 2) [profile-generate] for x86_64-unknown-linux-gnu with rustc 1.96.1"
        );
        let error = NativeVideoBuildProfile::from_version(&version)
            .expect_err("generation is not a consumer");
        assert!(
            error.contains("instrumentation cannot be measured"),
            "{error}"
        );
    }
}
