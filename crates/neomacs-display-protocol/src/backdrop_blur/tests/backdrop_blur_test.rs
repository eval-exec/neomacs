use super::*;
use crate::VisualConfig;
use crate::effect_command::{EffectName, EffectOperation, EffectPropertyName};

#[test]
fn blur_radius_validates_bounds_and_forbids_zero_in_nonzero_type() {
    assert_eq!(BlurRadius::try_new(0.0), Ok(BlurRadius::ZERO));
    assert_eq!(BlurRadius::try_new(128.0).map(BlurRadius::as_px), Ok(128.0));
    assert_eq!(
        BlurRadius::try_new(-1.0),
        Err(BlurConfigError::NegativeRadius(-1.0))
    );
    assert_eq!(
        BlurRadius::try_new(f32::NAN),
        Err(BlurConfigError::NonFiniteRadius)
    );
    assert_eq!(
        BlurRadius::try_new(f32::INFINITY),
        Err(BlurConfigError::NonFiniteRadius)
    );
    assert_eq!(
        BlurRadius::try_new(129.0),
        Err(BlurConfigError::RadiusExceedsMax(129.0))
    );

    assert_eq!(
        NonZeroBlurRadius::try_new(0.0),
        Err(BlurConfigError::ZeroRadius)
    );
    assert!(BlurRadius::ZERO.into_non_zero().is_none());
    let nz = NonZeroBlurRadius::try_new(12.0).expect("positive radius");
    assert_eq!(nz.scaled_physical_px(2.0), 24.0);
    assert_eq!(nz.scaled_physical_px(f32::NAN), 12.0);
}

#[test]
fn backdrop_blur_config_resolves_surfaces_and_unifies_frosted_glass() {
    let mut cfg = BackdropBlurConfig::default();
    let mut frosted = FrostedGlassConfig::default();
    assert!(!cfg.any_active(&frosted));
    assert_eq!(cfg.child_frame_material(), SurfaceBackdropBlur::Disabled);
    assert_eq!(
        cfg.mode_line_material(&frosted),
        SurfaceBackdropBlur::Disabled
    );
    assert_eq!(
        cfg.inactive_window_material(),
        SurfaceBackdropBlur::Disabled
    );

    // Enabling legacy frosted_glass automatically resolves to a real GPU blur material.
    frosted.enabled = true;
    frosted.blur = 8.0;
    frosted.opacity = 0.4;
    assert!(cfg.any_active(&frosted));
    match cfg.mode_line_material(&frosted) {
        SurfaceBackdropBlur::Enabled(material) => {
            assert_eq!(material.radius.as_px(), 8.0);
            assert!((material.tint.a - 0.1).abs() < 1e-5);
        }
        SurfaceBackdropBlur::Disabled => panic!("legacy frosted_glass must resolve enabled"),
    }

    // Enabling backdrop_blur with zero radius keeps surfaces cleanly disabled.
    cfg.enabled = true;
    cfg.radius = BlurRadius::ZERO;
    assert_eq!(cfg.child_frame_material(), SurfaceBackdropBlur::Disabled);

    // Positive radius enables child frames, mode line, and optional inactive windows.
    cfg.radius = BlurRadius::try_new(20.0).expect("valid radius");
    cfg.inactive_windows = true;
    assert!(cfg.child_frame_material().is_enabled());
    assert!(
        cfg.mode_line_material(&FrostedGlassConfig::default())
            .is_enabled()
    );
    assert!(cfg.inactive_window_material().is_enabled());
}

#[test]
fn kawase_plan_scales_pyramid_depth_monotonically_and_stops_at_1x1() {
    let w = NonZeroU32::new(1920).unwrap();
    let h = NonZeroU32::new(1080).unwrap();

    let tiny = KawaseBlurPlan::plan(w, h, 1.0);
    assert_eq!(tiny.levels().len(), 1);
    assert_eq!(tiny.levels()[0].width.get(), 960);
    assert_eq!(tiny.levels()[0].height.get(), 540);

    let medium = KawaseBlurPlan::plan(w, h, 16.0);
    let large = KawaseBlurPlan::plan(w, h, 64.0);
    assert!(medium.levels().len() > tiny.levels().len());
    assert!(large.levels().len() >= medium.levels().len());
    assert!(large.levels().len() <= MAX_KAWASE_LEVELS);

    // Tiny 2x2 source must stop cleanly once it reaches 1x1.
    let micro = KawaseBlurPlan::plan(
        NonZeroU32::new(2).unwrap(),
        NonZeroU32::new(2).unwrap(),
        64.0,
    );
    assert_eq!(micro.levels().len(), 1);
    assert_eq!(micro.levels()[0].width.get(), 1);
    assert_eq!(micro.levels()[0].height.get(), 1);
}

#[test]
fn window_backdrop_blur_resolves_all_modes_and_roundtrips_through_visual_config() {
    let mut cfg = WindowBackdropBlurConfig::default();
    assert_eq!(cfg.resolve(), OsBackdropBlur::Disabled);

    cfg.enabled = true;
    assert_eq!(cfg.resolve(), OsBackdropBlur::Auto);

    cfg.radius = WindowBlurRadius::try_new(24).expect("valid points");
    assert_eq!(
        cfg.resolve(),
        OsBackdropBlur::Radius(OsBlurRadius::try_new(24).unwrap())
    );

    cfg.material = OsBackdropMode::Mica;
    assert_eq!(
        cfg.resolve(),
        OsBackdropBlur::Material(OsBackdropMaterial::Mica)
    );

    cfg.material = OsBackdropMode::Disabled;
    assert_eq!(cfg.resolve(), OsBackdropBlur::Disabled);

    // Verify full VisualConfig effect-registry integration (set, get, schema, without_visual_effects).
    let base = VisualConfig::default();
    let updated = base
        .apply_effects(&[
            EffectOperation::Set {
                effect: EffectName::from("backdrop-blur"),
                properties: vec![
                    (EffectPropertyName::from("enabled"), EffectValue::Bool(true)),
                    (
                        EffectPropertyName::from("radius"),
                        EffectValue::Number(24.0),
                    ),
                    (
                        EffectPropertyName::from("inactive-windows"),
                        EffectValue::Bool(true),
                    ),
                ],
            },
            EffectOperation::Set {
                effect: EffectName::from("window-backdrop-blur"),
                properties: vec![
                    (EffectPropertyName::from("enabled"), EffectValue::Bool(true)),
                    (
                        EffectPropertyName::from("material"),
                        EffectValue::Symbol("acrylic".to_owned()),
                    ),
                ],
            },
        ])
        .expect("apply backdrop blur operations");

    assert!(updated.effects.backdrop_blur.enabled);
    assert_eq!(updated.effects.backdrop_blur.radius.as_px(), 24.0);
    assert!(updated.effects.backdrop_blur.inactive_windows);
    assert_eq!(
        updated.window_backdrop_blur.resolve(),
        OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)
    );
    assert!(crate::effect_config::schema_for("backdrop-blur").is_some());
    assert!(crate::effect_config::schema_for("window-backdrop-blur").is_some());

    let disabled = updated.without_visual_effects();
    assert!(!disabled.effects.backdrop_blur.enabled);
    assert_eq!(
        disabled.window_backdrop_blur.resolve(),
        OsBackdropBlur::Disabled
    );
}

#[test]
fn serde_deserialization_enforces_blur_newtype_invariants() {
    assert!(serde_json::from_str::<NonZeroBlurRadius>("0.0").is_err());
    assert!(serde_json::from_str::<BlurRadius>("-1.0").is_err());
    assert!(serde_json::from_str::<BlurRadius>("200.0").is_err());
    assert!(serde_json::from_str::<BlurSaturation>("4.0").is_err());
    assert!(serde_json::from_str::<BlurNoiseOpacity>("0.5").is_err());
    assert!(serde_json::from_str::<OsBlurRadius>("0").is_err());
    assert!(serde_json::from_str::<WindowBlurRadius>("101").is_err());

    assert_eq!(
        serde_json::from_str::<NonZeroBlurRadius>("12.5")
            .unwrap()
            .as_px(),
        12.5
    );
    assert_eq!(
        serde_json::from_str::<WindowBlurRadius>("20")
            .unwrap()
            .get(),
        20
    );
}

#[test]
fn kawase_plan_spread_remains_monotonic_across_level_boundaries_and_beyond_level_cap() {
    let w = NonZeroU32::new(1920).unwrap();
    let h = NonZeroU32::new(1080).unwrap();

    // Continuous across r = 2.0 (level 1 low-radius branch -> log2 branch).
    let r19 = KawaseBlurPlan::plan(w, h, 1.9);
    let r20 = KawaseBlurPlan::plan(w, h, 2.0);
    assert_eq!(r19.levels().len(), 1);
    assert_eq!(r20.levels().len(), 1);
    assert!(
        r20.downsample_offset() > r19.downsample_offset(),
        "r=2.0 offset ({}) must exceed r=1.9 offset ({})",
        r20.downsample_offset(),
        r19.downsample_offset()
    );

    // Strictly monotonic past MAX_KAWASE_LEVELS = 5 (r = 32 -> 63.9 -> 64 -> 64.1 -> 128 -> 256).
    let capped_radii = [32.0_f32, 48.0, 63.9, 64.0, 64.1, 96.0, 128.0, 256.0];
    let mut prev_offset = 0.0_f32;
    for r in capped_radii {
        let plan = KawaseBlurPlan::plan(w, h, r);
        assert_eq!(plan.levels().len(), MAX_KAWASE_LEVELS);
        assert!(
            plan.downsample_offset() > prev_offset,
            "at r={r}, offset {} must strictly exceed previous {prev_offset}",
            plan.downsample_offset()
        );
        assert_eq!(plan.downsample_offset(), plan.upsample_offset());
        prev_offset = plan.downsample_offset();
    }

    // Tiny surface that clamps before MAX_KAWASE_LEVELS still increases offset monotonically.
    let tiny = NonZeroU32::new(8).unwrap();
    let t16 = KawaseBlurPlan::plan(tiny, tiny, 16.0);
    let t64 = KawaseBlurPlan::plan(tiny, tiny, 64.0);
    assert!(t64.downsample_offset() > t16.downsample_offset());
}
