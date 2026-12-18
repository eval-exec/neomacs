use super::*;
use crate::types::FaceId;
use crate::{
    CursorAnimStyle, EffectOperation, EffectValue, TransitionEasing, TransitionEffect, VisualConfig,
};
use std::time::Duration;

#[test]
fn named_effect_properties_apply_without_resetting_unspecified_properties() {
    let effects = EffectsConfig::default();
    let updated = effects
        .apply_effects(&[EffectOperation::set(
            "cursor-glow",
            [
                ("enabled", EffectValue::Bool(true)),
                ("color", EffectValue::String("#66ccff".to_owned())),
                ("radius", EffectValue::Number(48.0)),
            ],
        )])
        .unwrap();

    assert!(updated.cursor_glow.enabled);
    let (red, green, blue) = updated.cursor_glow.color;
    assert!((red - 0.132_868_33).abs() < f32::EPSILON);
    assert!((green - 0.603_827_4).abs() < f32::EPSILON);
    assert_eq!(blue, 1.0);
    assert_eq!(updated.cursor_glow.radius, 48.0);
    assert_eq!(updated.cursor_glow.opacity, effects.cursor_glow.opacity);
    assert!(updated.effect_values("cursor-glow").unwrap().contains(&(
        "color".to_owned(),
        EffectValue::String("#66CCFF".to_owned())
    )));
}

#[test]
fn cursor_color_cycle_rate_round_trips_through_the_effect_registry() {
    let configured = EffectsConfig::default()
        .apply_effects(&[EffectOperation::set(
            "cursor-color-cycle",
            [("fps", EffectValue::Integer(12))],
        )])
        .unwrap();

    assert_eq!(configured.cursor_color_cycle.fps.get(), 12);
    assert!(
        configured
            .effect_values("cursor-color-cycle")
            .unwrap()
            .contains(&("fps".to_owned(), EffectValue::Integer(12)))
    );
}

#[test]
fn cursor_color_cycle_opt_out_survives_updates_and_reset_restores_default_on() {
    let defaults = VisualConfig::default();
    assert!(defaults.effects.cursor_color_cycle.enabled);
    let disabled = defaults
        .apply_effects(&[EffectOperation::set(
            "cursor-color-cycle",
            [("enabled", EffectValue::Bool(false))],
        )])
        .unwrap();
    let updated = disabled
        .apply_effects(&[EffectOperation::set(
            "cursor-color-cycle",
            [("fps", EffectValue::Integer(12))],
        )])
        .unwrap();
    let restored: VisualConfig =
        serde_json::from_value(serde_json::to_value(&updated).unwrap()).unwrap();
    assert!(!restored.effects.cursor_color_cycle.enabled);
    assert_eq!(restored.effects.cursor_color_cycle.fps.get(), 12);
    assert!(
        restored
            .effect_values("cursor-color-cycle")
            .unwrap()
            .contains(&("enabled".to_owned(), EffectValue::Bool(false)))
    );
    let reset = restored
        .apply_effects(&[EffectOperation::reset("cursor-color-cycle")])
        .unwrap();
    assert!(reset.effects.cursor_color_cycle.enabled);
    assert_eq!(reset.effects.cursor_color_cycle.fps.get(), 24);
}

#[test]
fn cursor_color_cycle_rejects_zero_rate_at_the_control_plane() {
    let error = EffectsConfig::default()
        .apply_effects(&[EffectOperation::set(
            "cursor-color-cycle",
            [("fps", EffectValue::Integer(0))],
        )])
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "effect `cursor-color-cycle` property `fps` expects a positive integer"
    );
}

#[test]
fn one_registry_handles_non_cursor_effects_and_reports_their_own_properties() {
    let updated = EffectsConfig::default()
        .apply_effects(&[EffectOperation::set(
            "rain-effect",
            [
                ("enabled", EffectValue::Bool(true)),
                ("drop-count", EffectValue::Integer(42)),
                ("speed", EffectValue::Number(80.0)),
            ],
        )])
        .unwrap();

    assert!(updated.rain_effect.enabled);
    assert_eq!(updated.rain_effect.drop_count, 42);
    assert_eq!(updated.rain_effect.speed, 80.0);
    assert!(updated.effect_names().contains(&"rain-effect".to_owned()));
    assert!(
        updated
            .effect_values("rain-effect")
            .unwrap()
            .iter()
            .any(|(name, value)| name == "drop-count" && value == &EffectValue::Integer(42))
    );
}

#[test]
fn effect_updates_reject_unknown_properties_and_wrong_types() {
    let effects = EffectsConfig::default();

    let unknown = effects
        .apply_effects(&[EffectOperation::set(
            "cursor-glow",
            [("raduis", EffectValue::Number(12.0))],
        )])
        .unwrap_err();
    assert_eq!(
        unknown.to_string(),
        "effect `cursor-glow` has no property `raduis`"
    );

    let wrong_type = effects
        .apply_effects(&[EffectOperation::set(
            "cursor-glow",
            [("radius", EffectValue::String("wide".to_owned()))],
        )])
        .unwrap_err();
    assert_eq!(
        wrong_type.to_string(),
        "effect `cursor-glow` property `radius` expects a number"
    );
}

#[test]
fn profiles_are_atomic_and_reset_uses_the_rust_default() {
    let effects = EffectsConfig::default();
    let error = effects
        .apply_effects(&[
            EffectOperation::set("cursor-glow", [("enabled", EffectValue::Bool(true))]),
            EffectOperation::set("missing-effect", [("enabled", EffectValue::Bool(true))]),
        ])
        .unwrap_err();
    assert_eq!(error.to_string(), "unknown effect `missing-effect`");
    assert_eq!(effects, EffectsConfig::default());

    let changed = effects
        .apply_effects(&[EffectOperation::set(
            "cursor-glow",
            [
                ("enabled", EffectValue::Bool(true)),
                ("radius", EffectValue::Number(99.0)),
            ],
        )])
        .unwrap();
    let reset = changed
        .apply_effects(&[EffectOperation::reset("cursor-glow")])
        .unwrap();
    assert_eq!(reset.cursor_glow, CursorGlowConfig::default());
}

#[test]
fn variable_length_color_properties_do_not_depend_on_their_current_length() {
    let configured = EffectsConfig::default()
        .apply_effects(&[EffectOperation::set(
            "indent-guides",
            [(
                "rainbow-colors",
                EffectValue::List(vec![
                    EffectValue::String("#808080".to_owned()),
                    EffectValue::String("#00FF0080".to_owned()),
                ]),
            )],
        )])
        .unwrap();
    assert_eq!(
        configured.indent_guides.rainbow_colors,
        vec![
            (0.215_860_53, 0.215_860_53, 0.215_860_53, 1.0),
            (0.0, 1.0, 0.0, 128.0 / 255.0),
        ]
    );

    let replaced = configured
        .apply_effects(&[EffectOperation::set(
            "indent-guides",
            [(
                "rainbow-colors",
                EffectValue::List(vec![EffectValue::String("#0000FF".to_owned())]),
            )],
        )])
        .unwrap();
    assert_eq!(
        replaced.indent_guides.rainbow_colors,
        vec![(0.0, 0.0, 1.0, 1.0)]
    );
}

#[test]
fn one_registry_configures_motion_blink_and_window_transitions() {
    let configured = VisualConfig::default()
        .apply_effects(&[
            EffectOperation::set(
                "cursor-motion",
                [
                    ("enabled", EffectValue::Bool(true)),
                    ("speed", EffectValue::Number(18.0)),
                    ("style", EffectValue::Symbol("ease-in-out-cubic".to_owned())),
                    ("duration", EffectValue::Number(0.2)),
                ],
            ),
            EffectOperation::set("cursor-blink", [("interval", EffectValue::Number(0.35))]),
            EffectOperation::set(
                "scroll-transition",
                [
                    ("effect", EffectValue::Symbol("page-curl".to_owned())),
                    ("easing", EffectValue::Symbol("spring".to_owned())),
                ],
            ),
            EffectOperation::set(
                "theme-transition",
                [("easing", EffectValue::Symbol("linear".to_owned()))],
            ),
        ])
        .unwrap();

    assert_eq!(configured.cursor_motion.speed, 18.0);
    assert_eq!(
        configured.cursor_motion.style,
        CursorAnimStyle::EaseInOutCubic
    );
    assert_eq!(
        configured.cursor_motion.duration,
        Duration::from_millis(200)
    );
    assert_eq!(configured.cursor_blink.interval, Duration::from_millis(350));
    assert_eq!(
        configured.scroll_transition.effect,
        TransitionEffect::PageCurl
    );
    assert_eq!(
        configured.scroll_transition.easing,
        TransitionEasing::Spring
    );
    assert_eq!(
        configured.effects.theme_transition.easing,
        TransitionEasing::Linear
    );
    assert!(
        configured
            .effect_names()
            .contains(&"cursor-motion".to_owned())
    );
}

#[test]
fn buffer_transition_is_the_canonical_transition_configuration() {
    let defaults = VisualConfig::default();
    assert!(
        defaults
            .effect_names()
            .contains(&"buffer-transition".to_owned())
    );

    let configured = defaults
        .apply_effects(&[EffectOperation::set(
            "buffer-transition",
            [
                ("effect", EffectValue::Symbol("slide".to_owned())),
                ("axis", EffectValue::Symbol("vertical".to_owned())),
                ("direction", EffectValue::Symbol("backward".to_owned())),
            ],
        )])
        .expect("the semantic buffer-transition name is configurable");

    assert_eq!(configured.buffer_transition.effect, TransitionEffect::Slide);
    assert_eq!(
        configured.buffer_transition.axis,
        crate::TransitionAxisPreference::Vertical
    );
    assert_eq!(
        configured.buffer_transition.direction,
        crate::TransitionDirection::Backward
    );
}

#[test]
fn transition_defaults_match_lisp() {
    // lisp/neomacs-effects.el: buffer switches ship on as `crossfade'.
    // Scroll and cursor-size transitions stay off. The cursor-size duration
    // is 0.1s and applies once that option is enabled.
    let config = VisualConfig::default();
    assert!(config.buffer_transition.enabled);
    assert_eq!(config.buffer_transition.effect, TransitionEffect::Crossfade);
    assert!(!config.scroll_transition.enabled);
    assert!(!config.cursor_size_transition.enabled);
    assert_eq!(
        config.cursor_size_transition.duration,
        Duration::from_millis(100)
    );
}

#[test]
fn registry_rejects_renderer_unsafe_numeric_ranges() {
    let config = VisualConfig::default();

    for (effect, property, value) in [
        ("cursor-glow", "radius", -1.0),
        ("cursor-motion", "speed", -1.0),
        ("cursor-motion", "duration", -0.1),
        ("cursor-glow", "opacity", 1.1),
        ("cursor-motion", "trail-size", 1.1),
        ("cursor-color-cycle", "saturation", 1.1),
    ] {
        let error = config
            .apply_effects(&[EffectOperation::set(
                effect,
                [(property, EffectValue::Number(value))],
            )])
            .unwrap_err();
        assert!(
            error.to_string().contains("expects"),
            "unexpected validation error for {effect}.{property}: {error}"
        );
    }
}

#[test]
fn cursor_profile_baseline_disables_every_cursor_effect() {
    // The baseline is independent of the global Rust defaults: whatever a
    // cursor effect defaults to, a window-local profile starts from all-off
    // and enables only what it names.
    let baseline = EffectsConfig::cursor_profile_baseline();
    for name in baseline
        .effect_names()
        .into_iter()
        .filter(|name| name.starts_with("cursor-"))
    {
        for (property, value) in baseline.effect_values(&name).expect("registered effect") {
            if property == "enabled" {
                assert_eq!(
                    value,
                    EffectValue::Bool(false),
                    "{name} is enabled in the cursor profile baseline"
                );
            }
        }
    }
}

// ── Helper: assert a config is Clone + Debug ───────────────────────
fn assert_clone_debug<T: Clone + std::fmt::Debug>(v: &T) {
    let _ = v.clone();
    let _ = format!("{:?}", v);
}

// ── AccentStripConfig ──────────────────────────────────────────────
#[test]
fn accent_strip_defaults() {
    let c = AccentStripConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.width, 3.0);
    assert_clone_debug(&c);
}

// ── ArgylePatternConfig ────────────────────────────────────────────
#[test]
fn argyle_pattern_defaults() {
    let c = ArgylePatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.3, 0.3));
    assert_eq!(c.diamond_size, 30.0);
    assert_eq!(c.line_width, 1.0);
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── AuroraConfig ──────────────────────────────────────────────────
#[test]
fn aurora_defaults() {
    let c = AuroraConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color1, (0.2, 0.8, 0.4));
    assert_eq!(c.color2, (0.3, 0.4, 0.9));
    assert_eq!(c.height, 60.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.12);
    assert_clone_debug(&c);
}

// ── BasketWeaveConfig ─────────────────────────────────────────────
#[test]
fn basket_weave_defaults() {
    let c = BasketWeaveConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.55, 0.4, 0.25));
    assert_eq!(c.strip_width, 6.0);
    assert_eq!(c.strip_spacing, 20.0);
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── BgGradientConfig ──────────────────────────────────────────────
#[test]
fn bg_gradient_defaults() {
    let c = BgGradientConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.top, (0.0, 0.0, 0.0));
    assert_eq!(c.bottom, (0.0, 0.0, 0.0));
    assert_clone_debug(&c);
}

// ── BgPatternConfig ───────────────────────────────────────────────
#[test]
fn bg_pattern_defaults() {
    let c = BgPatternConfig::default();
    assert_eq!(c.style, 0);
    assert_eq!(c.spacing, 20.0);
    assert_eq!(c.color, (0.5, 0.5, 0.5));
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── BorderTransitionConfig ────────────────────────────────────────
#[test]
fn border_transition_defaults() {
    let c = BorderTransitionConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.active_color, (0.4, 0.6, 1.0));
    assert_eq!(c.duration_ms, 200);
    assert_clone_debug(&c);
}

// ── BreadcrumbConfig ──────────────────────────────────────────────
#[test]
fn breadcrumb_defaults() {
    let c = BreadcrumbConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.7);
    assert_clone_debug(&c);
}

// ── BreathingBorderConfig ─────────────────────────────────────────
#[test]
fn breathing_border_defaults() {
    let c = BreathingBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.5, 0.5));
    assert_eq!(c.min_opacity, 0.05);
    assert_eq!(c.max_opacity, 0.3);
    assert_eq!(c.cycle_ms, 3000);
    assert_clone_debug(&c);
}

// ── BrickWallConfig ───────────────────────────────────────────────
#[test]
fn brick_wall_defaults() {
    let c = BrickWallConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.4, 0.3));
    assert_eq!(c.width, 40.0);
    assert_eq!(c.height, 20.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── CelticKnotConfig ──────────────────────────────────────────────
#[test]
fn celtic_knot_defaults() {
    let c = CelticKnotConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.0, 0.6, 0.3));
    assert_eq!(c.scale, 60.0);
    assert_eq!(c.weave_speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── ChevronPatternConfig ──────────────────────────────────────────
#[test]
fn chevron_pattern_defaults() {
    let c = ChevronPatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.7, 0.5));
    assert_eq!(c.spacing, 40.0);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── CircuitTraceConfig ────────────────────────────────────────────
#[test]
fn circuit_trace_defaults() {
    let c = CircuitTraceConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.8, 0.4));
    assert_eq!(c.width, 2.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── ClickHaloConfig ───────────────────────────────────────────────
#[test]
fn click_halo_defaults() {
    let c = ClickHaloConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.duration_ms, 300);
    assert_eq!(c.max_radius, 30.0);
    assert_clone_debug(&c);
}

// ── ConcentricRingsConfig ─────────────────────────────────────────
#[test]
fn concentric_rings_defaults() {
    let c = ConcentricRingsConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.spacing, 30.0);
    assert_eq!(c.expansion_speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── ConstellationConfig ───────────────────────────────────────────
#[test]
fn constellation_defaults() {
    let c = ConstellationConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.8, 1.0));
    assert_eq!(c.star_count, 50);
    assert_eq!(c.connect_dist, 80.0);
    assert_eq!(c.twinkle_speed, 1.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── CornerFoldConfig ──────────────────────────────────────────────
#[test]
fn corner_fold_defaults() {
    let c = CornerFoldConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.size, 20.0);
    assert_eq!(c.color, (0.6, 0.4, 0.2));
    assert_eq!(c.opacity, 0.5);
    assert_clone_debug(&c);
}

// ── CrosshatchPatternConfig ───────────────────────────────────────
#[test]
fn crosshatch_pattern_defaults() {
    let c = CrosshatchPatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.6, 0.4));
    assert_eq!(c.line_spacing, 20.0);
    assert_eq!(c.angle, 45.0);
    assert_eq!(c.speed, 0.3);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── CursorAuroraBorealisConfig ────────────────────────────────────
#[test]
fn cursor_aurora_borealis_defaults() {
    let c = CursorAuroraBorealisConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.9, 0.5));
    assert_eq!(c.band_count, 5);
    assert_eq!(c.shimmer_speed, 1.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── CursorBubbleConfig ────────────────────────────────────────────
#[test]
fn cursor_bubble_defaults() {
    let c = CursorBubbleConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.8, 1.0));
    assert_eq!(c.count, 6);
    assert_eq!(c.rise_speed, 80.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorCandleFlameConfig ───────────────────────────────────────
#[test]
fn cursor_candle_flame_defaults() {
    let c = CursorCandleFlameConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.7, 0.2));
    assert_eq!(c.height, 20);
    assert_eq!(c.flicker_speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorColorCycleConfig ────────────────────────────────────────
#[test]
fn cursor_color_cycle_defaults() {
    let c = CursorColorCycleConfig::default();
    assert!(c.enabled);
    // The product default keeps the 24 Hz cap rather than display-rate updates.
    assert_eq!(c.fps.get(), 24);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.saturation, 0.8);
    assert_eq!(c.lightness, 0.6);
    assert_clone_debug(&c);
}

// ── CursorCometConfig ─────────────────────────────────────────────
#[test]
fn cursor_comet_defaults() {
    let c = CursorCometConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.trail_length, 5);
    assert_eq!(c.fade_ms, 300);
    assert_eq!(c.color, (0.5, 0.7, 1.0));
    assert_eq!(c.opacity, 0.6);
    assert_clone_debug(&c);
}

// ── CursorCompassConfig ───────────────────────────────────────────
#[test]
fn cursor_compass_defaults() {
    let c = CursorCompassConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.9, 0.6, 0.2));
    assert_eq!(c.size, 20.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorCompassNeedleConfig ─────────────────────────────────────
#[test]
fn cursor_compass_needle_defaults() {
    let c = CursorCompassNeedleConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.3, 0.3));
    assert_eq!(c.length, 20.0);
    assert_eq!(c.spin_speed, 2.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorCrosshairConfig ─────────────────────────────────────────
#[test]
fn cursor_crosshair_defaults() {
    let c = CursorCrosshairConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.5, 0.5));
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── CursorCrystalConfig ───────────────────────────────────────────
#[test]
fn cursor_crystal_defaults() {
    let c = CursorCrystalConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.9, 1.0));
    assert_eq!(c.facet_count, 6);
    assert_eq!(c.radius, 25.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorDnaHelixConfig ──────────────────────────────────────────
#[test]
fn cursor_dna_helix_defaults() {
    let c = CursorDnaHelixConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color1, (0.3, 0.9, 0.5));
    assert_eq!(c.color2, (0.5, 0.3, 0.9));
    assert_eq!(c.radius, 12.0);
    assert_eq!(c.speed, 1.5);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorElasticSnapConfig ───────────────────────────────────────
#[test]
fn cursor_elastic_snap_defaults() {
    let c = CursorElasticSnapConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.overshoot, 0.15);
    assert_eq!(c.duration_ms, 200);
    assert_clone_debug(&c);
}

// ── CursorErrorPulseConfig ────────────────────────────────────────
#[test]
fn cursor_error_pulse_defaults() {
    let c = CursorErrorPulseConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.2, 0.2));
    assert_eq!(c.duration_ms, 250);
    assert_clone_debug(&c);
}

// ── CursorFeatherConfig ───────────────────────────────────────────
#[test]
fn cursor_feather_defaults() {
    let c = CursorFeatherConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.9, 0.85, 0.7));
    assert_eq!(c.count, 4);
    assert_eq!(c.drift_speed, 1.0);
    assert_eq!(c.opacity, 0.18);
    assert_clone_debug(&c);
}

// ── CursorFireworkConfig ──────────────────────────────────────────
#[test]
fn cursor_firework_defaults() {
    let c = CursorFireworkConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.6, 0.2));
    assert_eq!(c.particle_count, 16);
    assert_eq!(c.burst_radius, 60.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorFlameConfig ─────────────────────────────────────────────
#[test]
fn cursor_flame_defaults() {
    let c = CursorFlameConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.5, 0.1));
    assert_eq!(c.particle_count, 10);
    assert_eq!(c.height, 40.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorGalaxyConfig ────────────────────────────────────────────
#[test]
fn cursor_galaxy_defaults() {
    let c = CursorGalaxyConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.8, 0.8, 1.0));
    assert_eq!(c.star_count, 30);
    assert_eq!(c.radius, 30.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorGhostConfig ─────────────────────────────────────────────
#[test]
fn cursor_ghost_defaults() {
    let c = CursorGhostConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.5, 1.0));
    assert_eq!(c.count, 4);
    assert_eq!(c.fade_ms, 600);
    assert_eq!(c.drift, 20.0);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── CursorGlowConfig ─────────────────────────────────────────────
#[test]
fn cursor_glow_defaults() {
    let c = CursorGlowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.radius, 30.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── CursorGravityWellConfig ───────────────────────────────────────
#[test]
fn cursor_gravity_well_defaults() {
    let c = CursorGravityWellConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.6, 1.0));
    assert_eq!(c.field_radius, 80.0);
    assert_eq!(c.line_count, 8);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorHeartbeatConfig ─────────────────────────────────────────
#[test]
fn cursor_heartbeat_defaults() {
    let c = CursorHeartbeatConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.3, 0.3));
    assert_eq!(c.bpm, 72.0);
    assert_eq!(c.max_radius, 50.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorLighthouseConfig ────────────────────────────────────────
#[test]
fn cursor_lighthouse_defaults() {
    let c = CursorLighthouseConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.9, 0.3));
    assert_eq!(c.beam_width, 15.0);
    assert_eq!(c.rotation_speed, 0.5);
    assert_eq!(c.beam_length, 200.0);
    assert_eq!(c.opacity, 0.12);
    assert_clone_debug(&c);
}

// ── CursorLightningConfig ─────────────────────────────────────────
#[test]
fn cursor_lightning_defaults() {
    let c = CursorLightningConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.8, 1.0));
    assert_eq!(c.bolt_count, 4);
    assert_eq!(c.max_length, 50.0);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── CursorMagnetismConfig ─────────────────────────────────────────
#[test]
fn cursor_magnetism_defaults() {
    let c = CursorMagnetismConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.7, 1.0));
    assert_eq!(c.ring_count, 3);
    assert_eq!(c.duration_ms, 300);
    assert_eq!(c.opacity, 0.5);
    assert_clone_debug(&c);
}

// ── CursorMetronomeConfig ─────────────────────────────────────────
#[test]
fn cursor_metronome_defaults() {
    let c = CursorMetronomeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.9, 0.5, 0.2));
    assert_eq!(c.tick_height, 20.0);
    assert_eq!(c.fade_ms, 300);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── CursorMothConfig ──────────────────────────────────────────────
#[test]
fn cursor_moth_defaults() {
    let c = CursorMothConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.9, 0.8, 0.5));
    assert_eq!(c.count, 5);
    assert_eq!(c.wing_size, 8.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorMothFlameConfig ─────────────────────────────────────────
#[test]
fn cursor_moth_flame_defaults() {
    let c = CursorMothFlameConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.8, 0.7, 0.5));
    assert_eq!(c.moth_count, 5);
    assert_eq!(c.orbit_speed, 1.0);
    assert_eq!(c.opacity, 0.18);
    assert_clone_debug(&c);
}

// ── CursorOrbitParticlesConfig ────────────────────────────────────
#[test]
fn cursor_orbit_particles_defaults() {
    let c = CursorOrbitParticlesConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.8, 0.3));
    assert_eq!(c.count, 6);
    assert_eq!(c.radius, 25.0);
    assert_eq!(c.speed, 1.5);
    assert_eq!(c.opacity, 0.35);
    assert_clone_debug(&c);
}

// ── CursorParticlesConfig ─────────────────────────────────────────
#[test]
fn cursor_particles_defaults() {
    let c = CursorParticlesConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.6, 0.2));
    assert_eq!(c.count, 6);
    assert_eq!(c.lifetime_ms, 800);
    assert_eq!(c.gravity, 120.0);
    assert_clone_debug(&c);
}

// ── CursorPendulumConfig ──────────────────────────────────────────
#[test]
fn cursor_pendulum_defaults() {
    let c = CursorPendulumConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.9, 0.7, 0.3));
    assert_eq!(c.arc_length, 40.0);
    assert_eq!(c.damping, 0.5);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorPixelDustConfig ─────────────────────────────────────────
#[test]
fn cursor_pixel_dust_defaults() {
    let c = CursorPixelDustConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.8, 0.8, 0.6));
    assert_eq!(c.count, 15);
    assert_eq!(c.scatter_speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorPlasmaBallConfig ────────────────────────────────────────
#[test]
fn cursor_plasma_ball_defaults() {
    let c = CursorPlasmaBallConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.3, 1.0));
    assert_eq!(c.tendril_count, 6);
    assert_eq!(c.arc_speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorPortalConfig ────────────────────────────────────────────
#[test]
fn cursor_portal_defaults() {
    let c = CursorPortalConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.2, 0.9));
    assert_eq!(c.radius, 30.0);
    assert_eq!(c.speed, 2.0);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorPrismConfig ─────────────────────────────────────────────
#[test]
fn cursor_prism_defaults() {
    let c = CursorPrismConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 1.0, 1.0));
    assert_eq!(c.ray_count, 7);
    assert_eq!(c.spread, 30.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── CursorPulseConfig ─────────────────────────────────────────────
#[test]
fn cursor_pulse_defaults() {
    let c = CursorPulseConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.min_opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorQuillPenConfig ──────────────────────────────────────────
#[test]
fn cursor_quill_pen_defaults() {
    let c = CursorQuillPenConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.15, 0.05));
    assert_eq!(c.trail_length, 8);
    assert_eq!(c.ink_speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorRadarConfig ─────────────────────────────────────────────
#[test]
fn cursor_radar_defaults() {
    let c = CursorRadarConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.9, 0.4));
    assert_eq!(c.radius, 40.0);
    assert_eq!(c.speed, 1.5);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorRippleRingConfig ────────────────────────────────────────
#[test]
fn cursor_ripple_ring_defaults() {
    let c = CursorRippleRingConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.8, 1.0));
    assert_eq!(c.max_radius, 60.0);
    assert_eq!(c.count, 3);
    assert_eq!(c.speed, 2.0);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorRippleWaveConfig ────────────────────────────────────────
#[test]
fn cursor_ripple_wave_defaults() {
    let c = CursorRippleWaveConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.ring_count, 3);
    assert_eq!(c.max_radius, 80.0);
    assert_eq!(c.duration_ms, 500);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorScopeConfig ─────────────────────────────────────────────
#[test]
fn cursor_scope_defaults() {
    let c = CursorScopeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.8, 0.2));
    assert_eq!(c.thickness, 1.0);
    assert_eq!(c.gap, 10.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorShadowConfig ────────────────────────────────────────────
#[test]
fn cursor_shadow_defaults() {
    let c = CursorShadowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.offset_x, 2.0);
    assert_eq!(c.offset_y, 2.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorShockwaveConfig ─────────────────────────────────────────
#[test]
fn cursor_shockwave_defaults() {
    let c = CursorShockwaveConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.6, 0.2));
    assert_eq!(c.radius, 80.0);
    assert_eq!(c.decay, 2.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorSnowflakeConfig ─────────────────────────────────────────
#[test]
fn cursor_snowflake_defaults() {
    let c = CursorSnowflakeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.8, 0.9, 1.0));
    assert_eq!(c.count, 8);
    assert_eq!(c.fall_speed, 30.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── CursorSonarPingConfig ─────────────────────────────────────────
#[test]
fn cursor_sonar_ping_defaults() {
    let c = CursorSonarPingConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.7, 1.0));
    assert_eq!(c.ring_count, 3);
    assert_eq!(c.max_radius, 60.0);
    assert_eq!(c.duration_ms, 600);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorSparkleBurstConfig ──────────────────────────────────────
#[test]
fn cursor_sparkle_burst_defaults() {
    let c = CursorSparkleBurstConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.85, 0.3));
    assert_eq!(c.count, 12);
    assert_eq!(c.radius, 30.0);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── CursorSparklerConfig ──────────────────────────────────────────
#[test]
fn cursor_sparkler_defaults() {
    let c = CursorSparklerConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.85, 0.3));
    assert_eq!(c.spark_count, 12);
    assert_eq!(c.burn_speed, 1.0);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorSpotlightConfig ─────────────────────────────────────────
#[test]
fn cursor_spotlight_defaults() {
    let c = CursorSpotlightConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.radius, 200.0);
    assert_eq!(c.intensity, 0.15);
    assert_eq!(c.color, (1.0, 1.0, 0.9));
    assert_clone_debug(&c);
}

// ── CursorStardustConfig ──────────────────────────────────────────
#[test]
fn cursor_stardust_defaults() {
    let c = CursorStardustConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.9, 0.5));
    assert_eq!(c.particle_count, 20);
    assert_eq!(c.fall_speed, 1.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── CursorTornadoConfig ───────────────────────────────────────────
#[test]
fn cursor_tornado_defaults() {
    let c = CursorTornadoConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.7, 1.0));
    assert_eq!(c.radius, 40.0);
    assert_eq!(c.particle_count, 12);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── CursorTrailFadeConfig ─────────────────────────────────────────
#[test]
fn cursor_trail_fade_defaults() {
    let c = CursorTrailFadeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.length, 8);
    assert_eq!(c.ms, 300);
    assert_clone_debug(&c);
}

// ── CursorWakeConfig ──────────────────────────────────────────────
#[test]
fn cursor_wake_defaults() {
    let c = CursorWakeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 120);
    assert_eq!(c.scale, 1.3);
    assert_clone_debug(&c);
}

// ── CursorWaterDropConfig ─────────────────────────────────────────
#[test]
fn cursor_water_drop_defaults() {
    let c = CursorWaterDropConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.6, 0.9));
    assert_eq!(c.ripple_count, 4);
    assert_eq!(c.expand_speed, 1.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── DepthShadowConfig ─────────────────────────────────────────────
#[test]
fn depth_shadow_defaults() {
    let c = DepthShadowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.layers, 3);
    assert_eq!(c.offset, 2.0);
    assert_eq!(c.color, (0.0, 0.0, 0.0));
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── DiamondLatticeConfig ──────────────────────────────────────────
#[test]
fn diamond_lattice_defaults() {
    let c = DiamondLatticeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.5, 0.9));
    assert_eq!(c.cell_size, 30.0);
    assert_eq!(c.shimmer_speed, 0.8);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── DotMatrixConfig ───────────────────────────────────────────────
#[test]
fn dot_matrix_defaults() {
    let c = DotMatrixConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 1.0, 0.3));
    assert_eq!(c.spacing, 12.0);
    assert_eq!(c.pulse_speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── EdgeGlowConfig ────────────────────────────────────────────────
#[test]
fn edge_glow_defaults() {
    let c = EdgeGlowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.height, 40.0);
    assert_eq!(c.opacity, 0.3);
    assert_eq!(c.fade_ms, 400);
    assert_clone_debug(&c);
}

// ── EdgeSnapConfig ────────────────────────────────────────────────
#[test]
fn edge_snap_defaults() {
    let c = EdgeSnapConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.5, 0.2));
    assert_eq!(c.duration_ms, 200);
    assert_clone_debug(&c);
}

// ── FishScaleConfig ───────────────────────────────────────────────
#[test]
fn fish_scale_defaults() {
    let c = FishScaleConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.6, 0.7));
    assert_eq!(c.size, 16.0);
    assert_eq!(c.row_offset, 0.5);
    assert_eq!(c.opacity, 0.04);
    assert_clone_debug(&c);
}

// ── FocusGradientBorderConfig ─────────────────────────────────────
#[test]
fn focus_gradient_border_defaults() {
    let c = FocusGradientBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.top_color, (0.3, 0.6, 1.0));
    assert_eq!(c.bot_color, (0.6, 0.3, 1.0));
    assert_eq!(c.width, 2.0);
    assert_eq!(c.opacity, 0.6);
    assert_clone_debug(&c);
}

// ── FocusModeConfig ───────────────────────────────────────────────
#[test]
fn focus_mode_defaults() {
    let c = FocusModeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── FocusRingConfig ───────────────────────────────────────────────
#[test]
fn focus_ring_defaults() {
    let c = FocusRingConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.opacity, 0.5);
    assert_eq!(c.dash_length, 8.0);
    assert_eq!(c.speed, 40.0);
    assert_clone_debug(&c);
}

// ── FrostBorderConfig ─────────────────────────────────────────────
#[test]
fn frost_border_defaults() {
    let c = FrostBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.85, 1.0));
    assert_eq!(c.width, 6.0);
    assert_eq!(c.opacity, 0.2);
    assert_clone_debug(&c);
}

// ── FrostedBorderConfig ───────────────────────────────────────────
#[test]
fn frosted_border_defaults() {
    let c = FrostedBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.width, 4.0);
    assert_eq!(c.opacity, 0.15);
    assert_eq!(c.color, (1.0, 1.0, 1.0));
    assert_clone_debug(&c);
}

// ── FrostedGlassConfig ────────────────────────────────────────────
#[test]
fn frosted_glass_defaults() {
    let c = FrostedGlassConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.3);
    assert_eq!(c.blur, 4.0);
    assert_clone_debug(&c);
}

// ── GuillocheConfig ───────────────────────────────────────────────
#[test]
fn guilloche_defaults() {
    let c = GuillocheConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.4, 0.7));
    assert_eq!(c.curve_count, 8);
    assert_eq!(c.wave_freq, 1.0);
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── HeaderShadowConfig ────────────────────────────────────────────
#[test]
fn header_shadow_defaults() {
    let c = HeaderShadowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.intensity, 0.3);
    assert_eq!(c.size, 6.0);
    assert_clone_debug(&c);
}

// ── HeatDistortionConfig ──────────────────────────────────────────
#[test]
fn heat_distortion_defaults() {
    let c = HeatDistortionConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.intensity, 0.3);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.edge_width, 30.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── HerringbonePatternConfig ──────────────────────────────────────
#[test]
fn herringbone_pattern_defaults() {
    let c = HerringbonePatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.5, 0.4));
    assert_eq!(c.tile_width, 20.0);
    assert_eq!(c.tile_height, 10.0);
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── HexGridConfig ─────────────────────────────────────────────────
#[test]
fn hex_grid_defaults() {
    let c = HexGridConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.6, 0.9));
    assert_eq!(c.cell_size, 40.0);
    assert_eq!(c.pulse_speed, 1.0);
    assert_eq!(c.opacity, 0.1);
    assert_clone_debug(&c);
}

// ── HoneycombDissolveConfig ───────────────────────────────────────
#[test]
fn honeycomb_dissolve_defaults() {
    let c = HoneycombDissolveConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.8, 0.6, 0.2));
    assert_eq!(c.cell_size, 30.0);
    assert_eq!(c.speed, 0.8);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── IdleDimConfig ─────────────────────────────────────────────────
#[test]
fn idle_dim_defaults() {
    let c = IdleDimConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.delay, Duration::from_secs(60));
    assert_eq!(c.opacity, 0.4);
    assert_eq!(c.fade_duration, Duration::from_millis(500));
    assert_clone_debug(&c);
}

// ── InactiveDimConfig ─────────────────────────────────────────────
#[test]
fn inactive_dim_defaults() {
    let c = InactiveDimConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── InactiveTintConfig ────────────────────────────────────────────
#[test]
fn inactive_tint_defaults() {
    let c = InactiveTintConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.1, 0.0));
    assert_eq!(c.opacity, 0.1);
    assert_clone_debug(&c);
}

// ── IndentGuidesConfig ────────────────────────────────────────────
#[test]
fn indent_guides_defaults() {
    let c = IndentGuidesConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.3, 0.3, 0.3));
    assert!(!c.rainbow_enabled);
    assert!(c.rainbow_colors.is_empty());
    assert_clone_debug(&c);
}

// ── KaleidoscopeConfig ────────────────────────────────────────────
#[test]
fn kaleidoscope_defaults() {
    let c = KaleidoscopeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.3, 0.9));
    assert_eq!(c.segments, 6);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.1);
    assert_clone_debug(&c);
}

// ── LightningBoltConfig ───────────────────────────────────────────
#[test]
fn lightning_bolt_defaults() {
    let c = LightningBoltConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.8, 1.0));
    assert_eq!(c.frequency, 1.0);
    assert_eq!(c.intensity, 0.8);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── LineAnimationConfig ───────────────────────────────────────────
#[test]
fn line_animation_defaults() {
    let c = LineAnimationConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 150);
    assert_clone_debug(&c);
}

// ── LineHighlightConfig ───────────────────────────────────────────
#[test]
fn line_highlight_defaults() {
    let c = LineHighlightConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.2, 0.3, 0.15));
    assert_clone_debug(&c);
}

// ── LineNumberPulseConfig ─────────────────────────────────────────
#[test]
fn line_number_pulse_defaults() {
    let c = LineNumberPulseConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.intensity, 0.3);
    assert_eq!(c.cycle_ms, 2000);
    assert_clone_debug(&c);
}

// ── MatrixRainConfig ──────────────────────────────────────────────
#[test]
fn matrix_rain_defaults() {
    let c = MatrixRainConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.0, 0.8, 0.2));
    assert_eq!(c.column_count, 40);
    assert_eq!(c.speed, 150.0);
    assert_eq!(c.opacity, 0.12);
    assert_clone_debug(&c);
}

// ── MinibufferHighlightConfig ─────────────────────────────────────
#[test]
fn minibuffer_highlight_defaults() {
    let c = MinibufferHighlightConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── MinimapConfig ─────────────────────────────────────────────────
#[test]
fn minimap_defaults() {
    let c = MinimapConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.width, 80.0);
    assert_clone_debug(&c);
}

// ── ModeLineGradientConfig ────────────────────────────────────────
#[test]
fn mode_line_gradient_defaults() {
    let c = ModeLineGradientConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.left_color, (0.2, 0.3, 0.5));
    assert_eq!(c.right_color, (0.5, 0.3, 0.2));
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── ModeLineSeparatorConfig ───────────────────────────────────────
#[test]
fn mode_line_separator_defaults() {
    let c = ModeLineSeparatorConfig::default();
    assert_eq!(c.style, 0);
    assert_eq!(c.color, (0.0, 0.0, 0.0));
    assert_eq!(c.height, 3.0);
    assert_clone_debug(&c);
}

// ── ModeLineTransitionConfig ──────────────────────────────────────
#[test]
fn mode_line_transition_defaults() {
    let c = ModeLineTransitionConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 200);
    assert_clone_debug(&c);
}

// ── ModifiedIndicatorConfig ───────────────────────────────────────
#[test]
fn modified_indicator_defaults() {
    let c = ModifiedIndicatorConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.6, 0.2));
    assert_eq!(c.width, 3.0);
    assert_eq!(c.opacity, 0.8);
    assert_clone_debug(&c);
}

// ── MoirePatternConfig ────────────────────────────────────────────
#[test]
fn moire_pattern_defaults() {
    let c = MoirePatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.5, 0.8));
    assert_eq!(c.line_spacing, 8.0);
    assert_eq!(c.angle_offset, 5.0);
    assert_eq!(c.speed, 0.3);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── NeonBorderConfig ──────────────────────────────────────────────
#[test]
fn neon_border_defaults() {
    let c = NeonBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.0, 1.0, 0.8));
    assert_eq!(c.intensity, 0.6);
    assert_eq!(c.flicker, 0.1);
    assert_eq!(c.thickness, 3.0);
    assert_eq!(c.opacity, 0.4);
    assert_clone_debug(&c);
}

// ── NoiseFieldConfig ──────────────────────────────────────────────
#[test]
fn noise_field_defaults() {
    let c = NoiseFieldConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.7, 0.3));
    assert_eq!(c.scale, 50.0);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── NoiseGrainConfig ──────────────────────────────────────────────
#[test]
fn noise_grain_defaults() {
    let c = NoiseGrainConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.intensity, 0.03);
    assert_eq!(c.size, 2.0);
    assert_clone_debug(&c);
}

// ── PaddingGradientConfig ─────────────────────────────────────────
#[test]
fn padding_gradient_defaults() {
    let c = PaddingGradientConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.0, 0.0, 0.0));
    assert_eq!(c.opacity, 0.15);
    assert_eq!(c.width, 8.0);
    assert_clone_debug(&c);
}

// ── PlaidPatternConfig ────────────────────────────────────────────
#[test]
fn plaid_pattern_defaults() {
    let c = PlaidPatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.7, 0.3, 0.3));
    assert_eq!(c.band_width, 4.0);
    assert_eq!(c.band_spacing, 30.0);
    assert_eq!(c.opacity, 0.05);
    assert_clone_debug(&c);
}

// ── PlasmaBorderConfig ────────────────────────────────────────────
#[test]
fn plasma_border_defaults() {
    let c = PlasmaBorderConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color1, (1.0, 0.2, 0.5));
    assert_eq!(c.color2, (0.2, 0.5, 1.0));
    assert_eq!(c.width, 4.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── PrismEdgeConfig ───────────────────────────────────────────────
#[test]
fn prism_edge_defaults() {
    let c = PrismEdgeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.width, 6.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.saturation, 0.8);
    assert_eq!(c.opacity, 0.25);
    assert_clone_debug(&c);
}

// ── RainEffectConfig ──────────────────────────────────────────────
#[test]
fn rain_effect_defaults() {
    let c = RainEffectConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.6, 0.8));
    assert_eq!(c.drop_count, 30);
    assert_eq!(c.speed, 120.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── RegionGlowConfig ─────────────────────────────────────────────
#[test]
fn region_glow_defaults() {
    let c = RegionGlowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.face_id, FaceId::new(0));
    assert_eq!(c.radius, 6.0);
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── ResizePaddingConfig ───────────────────────────────────────────
#[test]
fn resize_padding_defaults() {
    let c = ResizePaddingConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 200);
    assert_eq!(c.max, 12.0);
    assert_clone_debug(&c);
}

// ── RotatingGearConfig ────────────────────────────────────────────
#[test]
fn rotating_gear_defaults() {
    let c = RotatingGearConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.7, 0.8));
    assert_eq!(c.size, 40.0);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── ScanlinesConfig ───────────────────────────────────────────────
#[test]
fn scanlines_defaults() {
    let c = ScanlinesConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.spacing, 2);
    assert_eq!(c.opacity, 0.08);
    assert_eq!(c.color, (0.0, 0.0, 0.0));
    assert_clone_debug(&c);
}

// ── ScrollBarConfig ───────────────────────────────────────────────
#[test]
fn scroll_bar_defaults() {
    let c = ScrollBarConfig::default();
    assert_eq!(c.width, 0);
    assert_eq!(c.thumb_radius, 0.4);
    assert_eq!(c.track_opacity, 0.6);
    assert_eq!(c.hover_brightness, 1.4);
    assert_clone_debug(&c);
}

// ── ScrollLineSpacingConfig ───────────────────────────────────────
#[test]
fn scroll_line_spacing_defaults() {
    let c = ScrollLineSpacingConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.max, 6.0);
    assert_eq!(c.duration_ms, 200);
    assert_clone_debug(&c);
}

// ── ScrollMomentumConfig ──────────────────────────────────────────
#[test]
fn scroll_momentum_defaults() {
    let c = ScrollMomentumConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.fade_ms, 300);
    assert_eq!(c.width, 3.0);
    assert_clone_debug(&c);
}

// ── ScrollProgressConfig ──────────────────────────────────────────
#[test]
fn scroll_progress_defaults() {
    let c = ScrollProgressConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.height, 2.0);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.opacity, 0.8);
    assert_clone_debug(&c);
}

// ── ScrollVelocityFadeConfig ──────────────────────────────────────
#[test]
fn scroll_velocity_fade_defaults() {
    let c = ScrollVelocityFadeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.max_opacity, 0.15);
    assert_eq!(c.ms, 300);
    assert_clone_debug(&c);
}

// ── SearchPulseConfig ─────────────────────────────────────────────
#[test]
fn search_pulse_defaults() {
    let c = SearchPulseConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.face_id, FaceId::new(0));
    assert_clone_debug(&c);
}

// ── ShowWhitespaceConfig ──────────────────────────────────────────
#[test]
fn show_whitespace_defaults() {
    let c = ShowWhitespaceConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.4, 0.4, 0.3));
    assert_clone_debug(&c);
}

// ── SineWaveConfig ────────────────────────────────────────────────
#[test]
fn sine_wave_defaults() {
    let c = SineWaveConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.7, 1.0));
    assert_eq!(c.amplitude, 20.0);
    assert_eq!(c.wavelength, 80.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── SpiralVortexConfig ────────────────────────────────────────────
#[test]
fn spiral_vortex_defaults() {
    let c = SpiralVortexConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.2, 0.8));
    assert_eq!(c.arms, 4);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.1);
    assert_clone_debug(&c);
}

// ── StainedGlassConfig ────────────────────────────────────────────
#[test]
fn stained_glass_defaults() {
    let c = StainedGlassConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.08);
    assert_eq!(c.saturation, 0.6);
    assert_clone_debug(&c);
}

// ── SunburstPatternConfig ─────────────────────────────────────────
#[test]
fn sunburst_pattern_defaults() {
    let c = SunburstPatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.8, 0.3));
    assert_eq!(c.ray_count, 12);
    assert_eq!(c.speed, 0.5);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── TargetReticleConfig ───────────────────────────────────────────
#[test]
fn target_reticle_defaults() {
    let c = TargetReticleConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.2, 0.8, 0.2));
    assert_eq!(c.ring_count, 3);
    assert_eq!(c.pulse_speed, 1.0);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── TessellationConfig ────────────────────────────────────────────
#[test]
fn tessellation_defaults() {
    let c = TessellationConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.5, 0.7));
    assert_eq!(c.tile_size, 40.0);
    assert_eq!(c.rotation, 0.0);
    assert_eq!(c.opacity, 0.04);
    assert_clone_debug(&c);
}

// ── TextFadeInConfig ──────────────────────────────────────────────
#[test]
fn text_fade_in_defaults() {
    let c = TextFadeInConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 150);
    assert_clone_debug(&c);
}

// ── ThemeTransitionConfig ─────────────────────────────────────────
#[test]
fn theme_transition_defaults() {
    let c = ThemeTransitionConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration, Duration::from_millis(300));
    assert_eq!(c.easing, TransitionEasing::EaseOutQuad);
    assert_clone_debug(&c);
}

// ── TitleFadeConfig ───────────────────────────────────────────────
#[test]
fn title_fade_defaults() {
    let c = TitleFadeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 300);
    assert_clone_debug(&c);
}

// ── TopoContourConfig ─────────────────────────────────────────────
#[test]
fn topo_contour_defaults() {
    let c = TopoContourConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.7, 0.5));
    assert_eq!(c.spacing, 30.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.1);
    assert_clone_debug(&c);
}

// ── TrefoilKnotConfig ─────────────────────────────────────────────
#[test]
fn trefoil_knot_defaults() {
    let c = TrefoilKnotConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 0.9));
    assert_eq!(c.size, 80.0);
    assert_eq!(c.rotation_speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ── TypingHeatmapConfig ───────────────────────────────────────────
#[test]
fn typing_heatmap_defaults() {
    let c = TypingHeatmapConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (1.0, 0.4, 0.1));
    assert_eq!(c.fade_ms, 2000);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── TypingRippleConfig ────────────────────────────────────────────
#[test]
fn typing_ripple_defaults() {
    let c = TypingRippleConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.max_radius, 40.0);
    assert_eq!(c.duration_ms, 300);
    assert_clone_debug(&c);
}

// ── TypingSpeedConfig ─────────────────────────────────────────────
#[test]
fn typing_speed_defaults() {
    let c = TypingSpeedConfig::default();
    assert!(!c.enabled);
    assert_clone_debug(&c);
}

// ── VignetteConfig ────────────────────────────────────────────────
#[test]
fn vignette_defaults() {
    let c = VignetteConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.intensity, 0.3);
    assert_eq!(c.radius, 50.0);
    assert_clone_debug(&c);
}

// ── WarpGridConfig ────────────────────────────────────────────────
#[test]
fn warp_grid_defaults() {
    let c = WarpGridConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.5, 0.9));
    assert_eq!(c.density, 20);
    assert_eq!(c.amplitude, 5.0);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── WaveInterferenceConfig ────────────────────────────────────────
#[test]
fn wave_interference_defaults() {
    let c = WaveInterferenceConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.3, 0.5, 0.9));
    assert_eq!(c.wavelength, 30.0);
    assert_eq!(c.source_count, 3);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.08);
    assert_clone_debug(&c);
}

// ── WindowBorderRadiusConfig ──────────────────────────────────────
#[test]
fn window_border_radius_defaults() {
    let c = WindowBorderRadiusConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.radius, 8.0);
    assert_eq!(c.width, 1.0);
    assert_eq!(c.color, (0.5, 0.5, 0.5));
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── WindowContentShadowConfig ─────────────────────────────────────
#[test]
fn window_content_shadow_defaults() {
    let c = WindowContentShadowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.size, 6.0);
    assert_eq!(c.opacity, 0.15);
    assert_clone_debug(&c);
}

// ── WindowGlowConfig ──────────────────────────────────────────────
#[test]
fn window_glow_defaults() {
    let c = WindowGlowConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.4, 0.6, 1.0));
    assert_eq!(c.radius, 8.0);
    assert_eq!(c.intensity, 0.4);
    assert_clone_debug(&c);
}

// ── WindowModeTintConfig ──────────────────────────────────────────
#[test]
fn window_mode_tint_defaults() {
    let c = WindowModeTintConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.03);
    assert_clone_debug(&c);
}

// ── WindowSwitchFadeConfig ────────────────────────────────────────
#[test]
fn window_switch_fade_defaults() {
    let c = WindowSwitchFadeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.duration_ms, 200);
    assert_eq!(c.intensity, 0.15);
    assert_clone_debug(&c);
}

// ── WindowWatermarkConfig ─────────────────────────────────────────
#[test]
fn window_watermark_defaults() {
    let c = WindowWatermarkConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.opacity, 0.08);
    assert_eq!(c.threshold, 10);
    assert_clone_debug(&c);
}

// ── WrapIndicatorConfig ───────────────────────────────────────────
#[test]
fn wrap_indicator_defaults() {
    let c = WrapIndicatorConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.5, 0.6, 0.8));
    assert_eq!(c.opacity, 0.3);
    assert_clone_debug(&c);
}

// ── ZenModeConfig ─────────────────────────────────────────────────
#[test]
fn zen_mode_defaults() {
    let c = ZenModeConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.content_width_pct, 60.0);
    assert_eq!(c.margin_opacity, 0.3);
    assert_clone_debug(&c);
}

// ── ZigzagPatternConfig ───────────────────────────────────────────
#[test]
fn zigzag_pattern_defaults() {
    let c = ZigzagPatternConfig::default();
    assert!(!c.enabled);
    assert_eq!(c.color, (0.6, 0.4, 1.0));
    assert_eq!(c.amplitude, 15.0);
    assert_eq!(c.frequency, 0.1);
    assert_eq!(c.speed, 1.0);
    assert_eq!(c.opacity, 0.06);
    assert_clone_debug(&c);
}

// ═══════════════════════════════════════════════════════════════════
// EffectsConfig aggregate
// ═══════════════════════════════════════════════════════════════════

#[test]
fn effects_config_default_creates_all_sub_defaults() {
    let ec = EffectsConfig::default();
    // Spot-check that each sub-config has its expected default
    assert!(!ec.accent_strip.enabled);
    assert_eq!(ec.accent_strip.width, 3.0);
    assert_eq!(ec.argyle_pattern.diamond_size, 30.0);
    assert_eq!(ec.aurora.color1, (0.2, 0.8, 0.4));
    assert_eq!(ec.basket_weave.strip_width, 6.0);
    assert_eq!(ec.bg_gradient.top, (0.0, 0.0, 0.0));
    assert_eq!(ec.bg_pattern.style, 0);
    assert_eq!(ec.border_transition.duration_ms, 200);
    assert_eq!(ec.breadcrumb.opacity, 0.7);
    assert_eq!(ec.breathing_border.cycle_ms, 3000);
    assert_eq!(ec.brick_wall.width, 40.0);
    assert_eq!(ec.celtic_knot.scale, 60.0);
    assert_eq!(ec.chevron_pattern.spacing, 40.0);
    assert_eq!(ec.circuit_trace.width, 2.0);
    assert_eq!(ec.click_halo.max_radius, 30.0);
    assert_eq!(ec.concentric_rings.spacing, 30.0);
    assert_eq!(ec.constellation.star_count, 50);
    assert_eq!(ec.corner_fold.size, 20.0);
    assert_eq!(ec.crosshatch_pattern.angle, 45.0);
    assert_eq!(ec.cursor_aurora_borealis.band_count, 5);
    assert_eq!(ec.cursor_bubble.count, 6);
    assert_eq!(ec.cursor_candle_flame.height, 20);
    assert_eq!(ec.cursor_color_cycle.saturation, 0.8);
    assert_eq!(ec.cursor_comet.trail_length, 5);
    assert_eq!(ec.cursor_compass.size, 20.0);
    assert_eq!(ec.cursor_compass_needle.length, 20.0);
    assert_eq!(ec.cursor_crosshair.opacity, 0.15);
    assert_eq!(ec.cursor_crystal.facet_count, 6);
    assert_eq!(ec.cursor_dna_helix.radius, 12.0);
    assert_eq!(ec.cursor_elastic_snap.overshoot, 0.15);
    assert_eq!(ec.cursor_error_pulse.duration_ms, 250);
    assert_eq!(ec.cursor_feather.count, 4);
    assert_eq!(ec.cursor_firework.particle_count, 16);
    assert_eq!(ec.cursor_flame.particle_count, 10);
    assert_eq!(ec.cursor_galaxy.star_count, 30);
    assert_eq!(ec.cursor_ghost.count, 4);
    assert_eq!(ec.cursor_glow.radius, 30.0);
    assert_eq!(ec.cursor_gravity_well.field_radius, 80.0);
    assert_eq!(ec.cursor_heartbeat.bpm, 72.0);
    assert_eq!(ec.cursor_lighthouse.beam_length, 200.0);
    assert_eq!(ec.cursor_lightning.bolt_count, 4);
    assert_eq!(ec.cursor_magnetism.ring_count, 3);
    assert_eq!(ec.cursor_metronome.tick_height, 20.0);
    assert_eq!(ec.cursor_moth.wing_size, 8.0);
    assert_eq!(ec.cursor_moth_flame.moth_count, 5);
    assert_eq!(ec.cursor_orbit_particles.count, 6);
    assert_eq!(ec.cursor_particles.lifetime_ms, 800);
    assert_eq!(ec.cursor_pendulum.arc_length, 40.0);
    assert_eq!(ec.cursor_pixel_dust.count, 15);
    assert_eq!(ec.cursor_plasma_ball.tendril_count, 6);
    assert_eq!(ec.cursor_portal.radius, 30.0);
    assert_eq!(ec.cursor_prism.ray_count, 7);
    assert_eq!(ec.cursor_pulse.min_opacity, 0.3);
    assert_eq!(ec.cursor_quill_pen.trail_length, 8);
    assert_eq!(ec.cursor_radar.radius, 40.0);
    assert_eq!(ec.cursor_ripple_ring.count, 3);
    assert_eq!(ec.cursor_ripple_wave.ring_count, 3);
    assert_eq!(ec.cursor_scope.gap, 10.0);
    assert_eq!(ec.cursor_shadow.offset_x, 2.0);
    assert_eq!(ec.cursor_shockwave.decay, 2.0);
    assert_eq!(ec.cursor_snowflake.count, 8);
    assert_eq!(ec.cursor_sonar_ping.ring_count, 3);
    assert_eq!(ec.cursor_sparkle_burst.count, 12);
    assert_eq!(ec.cursor_sparkler.spark_count, 12);
    assert_eq!(ec.cursor_spotlight.radius, 200.0);
    assert_eq!(ec.cursor_stardust.particle_count, 20);
    assert_eq!(ec.cursor_tornado.particle_count, 12);
    assert_eq!(ec.cursor_trail_fade.length, 8);
    assert_eq!(ec.cursor_wake.duration_ms, 120);
    assert_eq!(ec.cursor_water_drop.ripple_count, 4);
    assert_eq!(ec.depth_shadow.layers, 3);
    assert_eq!(ec.diamond_lattice.cell_size, 30.0);
    assert_eq!(ec.dot_matrix.spacing, 12.0);
    assert_eq!(ec.edge_glow.height, 40.0);
    assert_eq!(ec.edge_snap.duration_ms, 200);
    assert_eq!(ec.fish_scale.size, 16.0);
    assert_eq!(ec.focus_gradient_border.width, 2.0);
    assert_eq!(ec.focus_mode.opacity, 0.4);
    assert_eq!(ec.focus_ring.dash_length, 8.0);
    assert_eq!(ec.frost_border.width, 6.0);
    assert_eq!(ec.frosted_border.width, 4.0);
    assert_eq!(ec.frosted_glass.blur, 4.0);
    assert_eq!(ec.guilloche.curve_count, 8);
    assert_eq!(ec.header_shadow.size, 6.0);
    assert_eq!(ec.heat_distortion.edge_width, 30.0);
    assert_eq!(ec.herringbone_pattern.tile_width, 20.0);
    assert_eq!(ec.hex_grid.cell_size, 40.0);
    assert_eq!(ec.honeycomb_dissolve.cell_size, 30.0);
    assert_eq!(ec.idle_dim.delay, Duration::from_secs(60));
    assert_eq!(ec.inactive_dim.opacity, 0.15);
    assert_eq!(ec.inactive_tint.opacity, 0.1);
    assert!(ec.indent_guides.rainbow_colors.is_empty());
    assert_eq!(ec.kaleidoscope.segments, 6);
    assert_eq!(ec.lightning_bolt.frequency, 1.0);
    assert_eq!(ec.line_animation.duration_ms, 150);
    assert_eq!(ec.line_highlight.color, (0.2, 0.2, 0.3, 0.15));
    assert_eq!(ec.line_number_pulse.cycle_ms, 2000);
    assert_eq!(ec.matrix_rain.column_count, 40);
    assert_eq!(ec.minibuffer_highlight.opacity, 0.25);
    assert_eq!(ec.minimap.width, 80.0);
    assert_eq!(ec.mode_line_gradient.opacity, 0.3);
    assert_eq!(ec.mode_line_separator.height, 3.0);
    assert_eq!(ec.mode_line_transition.duration_ms, 200);
    assert_eq!(ec.modified_indicator.width, 3.0);
    assert_eq!(ec.moire_pattern.line_spacing, 8.0);
    assert_eq!(ec.neon_border.thickness, 3.0);
    assert_eq!(ec.noise_field.scale, 50.0);
    assert_eq!(ec.noise_grain.intensity, 0.03);
    assert_eq!(ec.padding_gradient.width, 8.0);
    assert_eq!(ec.plaid_pattern.band_width, 4.0);
    assert_eq!(ec.plasma_border.width, 4.0);
    assert_eq!(ec.prism_edge.width, 6.0);
    assert_eq!(ec.rain_effect.drop_count, 30);
    assert_eq!(ec.region_glow.radius, 6.0);
    assert_eq!(ec.resize_padding.max, 12.0);
    assert_eq!(ec.rotating_gear.size, 40.0);
    assert_eq!(ec.scanlines.spacing, 2);
    assert_eq!(ec.scroll_bar.width, 0);
    assert_eq!(ec.scroll_line_spacing.max, 6.0);
    assert_eq!(ec.scroll_momentum.fade_ms, 300);
    assert_eq!(ec.scroll_progress.height, 2.0);
    assert_eq!(ec.scroll_velocity_fade.max_opacity, 0.15);
    assert_eq!(ec.search_pulse.face_id, FaceId::new(0));
    assert_eq!(ec.show_whitespace.color, (0.4, 0.4, 0.4, 0.3));
    assert_eq!(ec.sine_wave.amplitude, 20.0);
    assert_eq!(ec.spiral_vortex.arms, 4);
    assert_eq!(ec.stained_glass.saturation, 0.6);
    assert_eq!(ec.sunburst_pattern.ray_count, 12);
    assert_eq!(ec.target_reticle.ring_count, 3);
    assert_eq!(ec.tessellation.tile_size, 40.0);
    assert_eq!(ec.text_fade_in.duration_ms, 150);
    assert_eq!(ec.theme_transition.duration, Duration::from_millis(300));
    assert_eq!(ec.title_fade.duration_ms, 300);
    assert_eq!(ec.topo_contour.spacing, 30.0);
    assert_eq!(ec.trefoil_knot.size, 80.0);
    assert_eq!(ec.typing_heatmap.fade_ms, 2000);
    assert_eq!(ec.typing_ripple.max_radius, 40.0);
    assert!(!ec.typing_speed.enabled);
    assert_eq!(ec.vignette.intensity, 0.3);
    assert_eq!(ec.warp_grid.density, 20);
    assert_eq!(ec.wave_interference.source_count, 3);
    assert_eq!(ec.window_border_radius.radius, 8.0);
    assert_eq!(ec.window_content_shadow.size, 6.0);
    assert_eq!(ec.window_glow.radius, 8.0);
    assert_eq!(ec.window_mode_tint.opacity, 0.03);
    assert_eq!(ec.window_switch_fade.duration_ms, 200);
    assert_eq!(ec.window_watermark.threshold, 10);
    assert_eq!(ec.wrap_indicator.opacity, 0.3);
    assert_eq!(ec.zen_mode.content_width_pct, 60.0);
    assert_eq!(ec.zigzag_pattern.amplitude, 15.0);
}

#[test]
fn effects_config_clone_is_independent() {
    let mut a = EffectsConfig::default();
    a.accent_strip.enabled = true;
    a.accent_strip.width = 99.0;
    a.aurora.opacity = 0.99;
    a.indent_guides.rainbow_colors.push((1.0, 0.0, 0.0, 1.0));

    let b = a.clone();
    assert!(b.accent_strip.enabled);
    assert_eq!(b.accent_strip.width, 99.0);
    assert_eq!(b.aurora.opacity, 0.99);
    assert_eq!(b.indent_guides.rainbow_colors.len(), 1);
    assert_eq!(b.indent_guides.rainbow_colors[0], (1.0, 0.0, 0.0, 1.0));

    // Verify independence: mutating b should not affect a
    let mut b = b;
    b.accent_strip.width = 1.0;
    assert_eq!(a.accent_strip.width, 99.0);
}

#[test]
fn effects_config_debug_format() {
    let ec = EffectsConfig::default();
    let dbg = format!("{:?}", ec);
    // Should contain the struct name and field references
    assert!(dbg.contains("EffectsConfig"));
    assert!(dbg.contains("accent_strip"));
    assert!(dbg.contains("zigzag_pattern"));
}

// ═══════════════════════════════════════════════════════════════════
// Clone independence for individual configs
// ═══════════════════════════════════════════════════════════════════

#[test]
fn individual_config_clone_independence() {
    let a = CursorGlowConfig {
        enabled: true,
        radius: 100.0,
        ..Default::default()
    };
    let b = a.clone();
    assert!(b.enabled);
    assert_eq!(b.radius, 100.0);
}

#[test]
fn indent_guides_clone_with_vec() {
    let mut a = IndentGuidesConfig::default();
    a.rainbow_colors.push((1.0, 0.0, 0.0, 1.0));
    a.rainbow_colors.push((0.0, 1.0, 0.0, 0.5));
    let b = a.clone();
    assert_eq!(b.rainbow_colors.len(), 2);
    assert_eq!(b.rainbow_colors[0], (1.0, 0.0, 0.0, 1.0));
    assert_eq!(b.rainbow_colors[1], (0.0, 1.0, 0.0, 0.5));
}

// ═══════════════════════════════════════════════════════════════════
// Mutation / field writability
// ═══════════════════════════════════════════════════════════════════

#[test]
fn config_fields_are_mutable() {
    let mut c = AuroraConfig::default();
    assert!(!c.enabled);
    c.enabled = true;
    c.color1 = (1.0, 1.0, 1.0);
    c.color2 = (0.0, 0.0, 0.0);
    c.height = 999.0;
    c.speed = 42.0;
    c.opacity = 1.0;
    assert!(c.enabled);
    assert_eq!(c.color1, (1.0, 1.0, 1.0));
    assert_eq!(c.height, 999.0);
}

// ═══════════════════════════════════════════════════════════════════
// Edge cases: numeric fields sanity
// ═══════════════════════════════════════════════════════════════════

#[test]
fn all_opacity_defaults_are_in_zero_to_one() {
    // Spot-check a representative sample of opacity fields to ensure
    // they fall in the [0.0, 1.0] range.
    let ec = EffectsConfig::default();
    let opacities: Vec<f32> = vec![
        ec.argyle_pattern.opacity,
        ec.aurora.opacity,
        ec.basket_weave.opacity,
        ec.bg_pattern.opacity,
        ec.breadcrumb.opacity,
        ec.breathing_border.min_opacity,
        ec.breathing_border.max_opacity,
        ec.brick_wall.opacity,
        ec.celtic_knot.opacity,
        ec.chevron_pattern.opacity,
        ec.circuit_trace.opacity,
        ec.concentric_rings.opacity,
        ec.constellation.opacity,
        ec.corner_fold.opacity,
        ec.crosshatch_pattern.opacity,
        ec.cursor_aurora_borealis.opacity,
        ec.cursor_bubble.opacity,
        ec.cursor_candle_flame.opacity,
        ec.cursor_comet.opacity,
        ec.cursor_compass.opacity,
        ec.cursor_compass_needle.opacity,
        ec.cursor_crosshair.opacity,
        ec.cursor_crystal.opacity,
        ec.cursor_dna_helix.opacity,
        ec.cursor_feather.opacity,
        ec.cursor_firework.opacity,
        ec.cursor_flame.opacity,
        ec.cursor_galaxy.opacity,
        ec.cursor_ghost.opacity,
        ec.cursor_glow.opacity,
        ec.cursor_gravity_well.opacity,
        ec.cursor_heartbeat.opacity,
        ec.cursor_lighthouse.opacity,
        ec.cursor_lightning.opacity,
        ec.cursor_magnetism.opacity,
        ec.cursor_metronome.opacity,
        ec.cursor_moth.opacity,
        ec.cursor_moth_flame.opacity,
        ec.cursor_orbit_particles.opacity,
        ec.cursor_pendulum.opacity,
        ec.cursor_pixel_dust.opacity,
        ec.cursor_plasma_ball.opacity,
        ec.cursor_portal.opacity,
        ec.cursor_prism.opacity,
        ec.cursor_pulse.min_opacity,
        ec.cursor_quill_pen.opacity,
        ec.cursor_radar.opacity,
        ec.cursor_ripple_ring.opacity,
        ec.cursor_ripple_wave.opacity,
        ec.cursor_scope.opacity,
        ec.cursor_shadow.opacity,
        ec.cursor_shockwave.opacity,
        ec.cursor_snowflake.opacity,
        ec.cursor_sonar_ping.opacity,
        ec.cursor_sparkle_burst.opacity,
        ec.cursor_sparkler.opacity,
        ec.cursor_stardust.opacity,
        ec.cursor_tornado.opacity,
        ec.cursor_water_drop.opacity,
        ec.depth_shadow.opacity,
        ec.diamond_lattice.opacity,
        ec.dot_matrix.opacity,
        ec.edge_glow.opacity,
        ec.fish_scale.opacity,
        ec.focus_gradient_border.opacity,
        ec.focus_mode.opacity,
        ec.focus_ring.opacity,
        ec.frost_border.opacity,
        ec.frosted_border.opacity,
        ec.frosted_glass.opacity,
        ec.guilloche.opacity,
        ec.heat_distortion.opacity,
        ec.herringbone_pattern.opacity,
        ec.hex_grid.opacity,
        ec.honeycomb_dissolve.opacity,
        ec.idle_dim.opacity,
        ec.inactive_dim.opacity,
        ec.inactive_tint.opacity,
        ec.kaleidoscope.opacity,
        ec.lightning_bolt.opacity,
        ec.matrix_rain.opacity,
        ec.minibuffer_highlight.opacity,
        ec.mode_line_gradient.opacity,
        ec.modified_indicator.opacity,
        ec.moire_pattern.opacity,
        ec.neon_border.opacity,
        ec.noise_field.opacity,
        ec.noise_grain.intensity,
        ec.padding_gradient.opacity,
        ec.plaid_pattern.opacity,
        ec.plasma_border.opacity,
        ec.prism_edge.opacity,
        ec.rain_effect.opacity,
        ec.region_glow.opacity,
        ec.rotating_gear.opacity,
        ec.scanlines.opacity,
        ec.scroll_bar.track_opacity,
        ec.scroll_progress.opacity,
        ec.scroll_velocity_fade.max_opacity,
        ec.sine_wave.opacity,
        ec.spiral_vortex.opacity,
        ec.stained_glass.opacity,
        ec.sunburst_pattern.opacity,
        ec.target_reticle.opacity,
        ec.tessellation.opacity,
        ec.topo_contour.opacity,
        ec.trefoil_knot.opacity,
        ec.typing_heatmap.opacity,
        ec.vignette.intensity,
        ec.warp_grid.opacity,
        ec.wave_interference.opacity,
        ec.window_border_radius.opacity,
        ec.window_content_shadow.opacity,
        ec.window_mode_tint.opacity,
        ec.window_switch_fade.intensity,
        ec.window_watermark.opacity,
        ec.wrap_indicator.opacity,
        ec.zen_mode.margin_opacity,
        ec.zigzag_pattern.opacity,
    ];
    for (i, &o) in opacities.iter().enumerate() {
        assert!(
            (0.0..=1.0).contains(&o),
            "opacity index {} has value {} outside [0.0, 1.0]",
            i,
            o
        );
    }
}

/// Decorative effects ship disabled. The cursor color cycle's history is
/// why this assertion is worth reading before changing it.
///
/// 1. It was default-on by accident: the Rust default said `true` while
///    `defcustom neomacs-cursor-color-cycle nil` held the real product
///    default, and the 2026-07-19 effects-API unification (eef2b1798)
///    deleted the defcustom without moving the default. Every GUI session
///    then ran a standing display-cadence demand -- 60 idle presents/s.
/// 2. P6.1 (66834c373) flipped the Rust default to `false`, restoring
///    opt-in and taking idle presents to 1.99/s.
/// 3. a89774d3f re-enabled it ON PURPOSE, as a product default with no
///    Lisp defcustom behind it, and paid for the cost the accidental
///    version could not: `fps` defaults to 24 rather than the display rate
///    (pinned in `cursor_color_cycle_defaults`), the demand is
///    compositor-only, and it is withdrawn while unfocused, blinked off,
///    or hollow. Measured on a headless two-frame idle session
///    (2026-08-12): 11.45 planned frames/s, inside the 24 Hz cap.
/// 4. Issue #750 restores opt-in deliberately: even capped compositor-only
///    animation creates standing demand in an otherwise idle focused editor.
///    Users can still enable it explicitly at the same 24 Hz default rate.
/// 5. 2026-11-22: the owner turned it back ON as a product default, with
///    the same bounds as item 3 (24 Hz cap, compositor-only, withdrawn while
///    unfocused, blinked off, or hollow). `:enabled nil` opts out.
///
/// So default-on here is a decision, not a leaked default, and it is the
/// only decorative effect enabled by default. Flipping it in either
/// direction is a product change: change this assertion deliberately or
/// not at all. The generated Custom option reads this Rust default;
/// avoid adding a separate literal Lisp default that can drift from it.
#[test]
fn default_enabled_fields_match_product_defaults() {
    let ec = EffectsConfig::default();
    // Exhaustive check of every decorative config that has an `enabled` field.
    let enabled_flags: Vec<bool> = vec![
        ec.accent_strip.enabled,
        ec.argyle_pattern.enabled,
        ec.aurora.enabled,
        ec.basket_weave.enabled,
        ec.bg_gradient.enabled,
        ec.border_transition.enabled,
        ec.breadcrumb.enabled,
        ec.breathing_border.enabled,
        ec.brick_wall.enabled,
        ec.celtic_knot.enabled,
        ec.chevron_pattern.enabled,
        ec.circuit_trace.enabled,
        ec.click_halo.enabled,
        ec.concentric_rings.enabled,
        ec.constellation.enabled,
        ec.corner_fold.enabled,
        ec.crosshatch_pattern.enabled,
        ec.cursor_aurora_borealis.enabled,
        ec.cursor_bubble.enabled,
        ec.cursor_candle_flame.enabled,
        ec.cursor_comet.enabled,
        ec.cursor_compass.enabled,
        ec.cursor_compass_needle.enabled,
        ec.cursor_crosshair.enabled,
        ec.cursor_crystal.enabled,
        ec.cursor_dna_helix.enabled,
        ec.cursor_elastic_snap.enabled,
        ec.cursor_error_pulse.enabled,
        ec.cursor_feather.enabled,
        ec.cursor_firework.enabled,
        ec.cursor_flame.enabled,
        ec.cursor_galaxy.enabled,
        ec.cursor_ghost.enabled,
        ec.cursor_glow.enabled,
        ec.cursor_gravity_well.enabled,
        ec.cursor_heartbeat.enabled,
        ec.cursor_lighthouse.enabled,
        ec.cursor_lightning.enabled,
        ec.cursor_magnetism.enabled,
        ec.cursor_metronome.enabled,
        ec.cursor_moth.enabled,
        ec.cursor_moth_flame.enabled,
        ec.cursor_orbit_particles.enabled,
        ec.cursor_particles.enabled,
        ec.cursor_pendulum.enabled,
        ec.cursor_pixel_dust.enabled,
        ec.cursor_plasma_ball.enabled,
        ec.cursor_portal.enabled,
        ec.cursor_prism.enabled,
        ec.cursor_pulse.enabled,
        ec.cursor_quill_pen.enabled,
        ec.cursor_radar.enabled,
        ec.cursor_ripple_ring.enabled,
        ec.cursor_ripple_wave.enabled,
        ec.cursor_scope.enabled,
        ec.cursor_shadow.enabled,
        ec.cursor_shockwave.enabled,
        ec.cursor_snowflake.enabled,
        ec.cursor_sonar_ping.enabled,
        ec.cursor_sparkle_burst.enabled,
        ec.cursor_sparkler.enabled,
        ec.cursor_spotlight.enabled,
        ec.cursor_stardust.enabled,
        ec.cursor_tornado.enabled,
        ec.cursor_trail_fade.enabled,
        ec.cursor_wake.enabled,
        ec.cursor_water_drop.enabled,
        ec.depth_shadow.enabled,
        ec.diamond_lattice.enabled,
        ec.dot_matrix.enabled,
        ec.edge_glow.enabled,
        ec.edge_snap.enabled,
        ec.fish_scale.enabled,
        ec.focus_gradient_border.enabled,
        ec.focus_mode.enabled,
        ec.focus_ring.enabled,
        ec.frost_border.enabled,
        ec.frosted_border.enabled,
        ec.frosted_glass.enabled,
        ec.guilloche.enabled,
        ec.header_shadow.enabled,
        ec.heat_distortion.enabled,
        ec.herringbone_pattern.enabled,
        ec.hex_grid.enabled,
        ec.honeycomb_dissolve.enabled,
        ec.idle_dim.enabled,
        ec.inactive_dim.enabled,
        ec.inactive_tint.enabled,
        ec.indent_guides.enabled,
        ec.indent_guides.rainbow_enabled,
        ec.kaleidoscope.enabled,
        ec.lightning_bolt.enabled,
        ec.line_animation.enabled,
        ec.line_highlight.enabled,
        ec.line_number_pulse.enabled,
        ec.matrix_rain.enabled,
        ec.minibuffer_highlight.enabled,
        ec.minimap.enabled,
        ec.mode_line_gradient.enabled,
        ec.mode_line_transition.enabled,
        ec.modified_indicator.enabled,
        ec.moire_pattern.enabled,
        ec.neon_border.enabled,
        ec.noise_field.enabled,
        ec.noise_grain.enabled,
        ec.padding_gradient.enabled,
        ec.plaid_pattern.enabled,
        ec.plasma_border.enabled,
        ec.prism_edge.enabled,
        ec.rain_effect.enabled,
        ec.region_glow.enabled,
        ec.resize_padding.enabled,
        ec.rotating_gear.enabled,
        ec.scanlines.enabled,
        ec.scroll_line_spacing.enabled,
        ec.scroll_momentum.enabled,
        ec.scroll_progress.enabled,
        ec.scroll_velocity_fade.enabled,
        ec.search_pulse.enabled,
        ec.show_whitespace.enabled,
        ec.sine_wave.enabled,
        ec.spiral_vortex.enabled,
        ec.stained_glass.enabled,
        ec.sunburst_pattern.enabled,
        ec.target_reticle.enabled,
        ec.tessellation.enabled,
        ec.text_fade_in.enabled,
        ec.theme_transition.enabled,
        ec.title_fade.enabled,
        ec.topo_contour.enabled,
        ec.trefoil_knot.enabled,
        ec.typing_heatmap.enabled,
        ec.typing_ripple.enabled,
        ec.typing_speed.enabled,
        ec.vignette.enabled,
        ec.warp_grid.enabled,
        ec.wave_interference.enabled,
        ec.window_border_radius.enabled,
        ec.window_content_shadow.enabled,
        ec.window_glow.enabled,
        ec.window_mode_tint.enabled,
        ec.window_switch_fade.enabled,
        ec.window_watermark.enabled,
        ec.wrap_indicator.enabled,
        ec.zen_mode.enabled,
        ec.zigzag_pattern.enabled,
    ];
    for (i, &e) in enabled_flags.iter().enumerate() {
        assert!(!e, "enabled flag at index {} was true", i);
    }
    // The one decorative effect that is on by default (item 5 above).
    assert!(ec.cursor_color_cycle.enabled);
}

// ═══════════════════════════════════════════════════════════════════
// Duration-typed fields
// ═══════════════════════════════════════════════════════════════════

#[test]
fn duration_fields_are_reasonable() {
    let idle = IdleDimConfig::default();
    assert!(idle.delay.as_secs() > 0);
    assert!(idle.fade_duration.as_millis() > 0);

    let theme = ThemeTransitionConfig::default();
    assert!(theme.duration.as_millis() > 0);
}

// ═══════════════════════════════════════════════════════════════════
// Configs without `enabled` field
// ═══════════════════════════════════════════════════════════════════

#[test]
fn configs_without_enabled_field() {
    // BgPatternConfig, ModeLineSeparatorConfig, ScrollBarConfig
    // have no `enabled` field — verify they still construct correctly
    let bp = BgPatternConfig::default();
    assert_eq!(bp.style, 0);

    let mls = ModeLineSeparatorConfig::default();
    assert_eq!(mls.style, 0);

    let sb = ScrollBarConfig::default();
    assert_eq!(sb.width, 0);
}

// ═══════════════════════════════════════════════════════════════════
// Color tuple fields sanity (all components in [0.0, 1.0])
// ═══════════════════════════════════════════════════════════════════

#[test]
fn color_components_in_valid_range() {
    // Spot-check a variety of color fields
    let colors: Vec<(f32, f32, f32)> = vec![
        ArgylePatternConfig::default().color,
        AuroraConfig::default().color1,
        AuroraConfig::default().color2,
        BasketWeaveConfig::default().color,
        CircuitTraceConfig::default().color,
        CursorGlowConfig::default().color,
        NeonBorderConfig::default().color,
        MatrixRainConfig::default().color,
        ZigzagPatternConfig::default().color,
    ];
    for (i, (r, g, b)) in colors.iter().enumerate() {
        assert!(
            (0.0..=1.0).contains(r) && (0.0..=1.0).contains(g) && (0.0..=1.0).contains(b),
            "color at index {} has component outside [0.0, 1.0]: ({}, {}, {})",
            i,
            r,
            g,
            b
        );
    }
}

#[test]
fn every_effect_in_the_registry_can_report_its_values() {
    // The registry is pure serde reflection over `VisualConfig`, and a property
    // that serializes to an object (anything but the `Duration` special case)
    // makes `effect_values` fail for the *whole* effect — which takes
    // `neomacs-effect-get` down for it and `neomacs-effects-apply`, which walks
    // every effect, down entirely. That failure is invisible from the Rust side
    // until someone asks from Lisp, so it is asserted here instead.
    let config = VisualConfig::default();
    for name in config.effect_names() {
        assert!(
            config.effect_values(&name).is_ok(),
            "effect `{name}` has a property the registry cannot represent; \
             give it scalar fields and convert internally, as `pane-motion` does"
        );
    }
}

#[test]
fn every_window_animation_slot_reaches_the_registry_as_scalars() {
    use crate::motion_spec::MotionSpec;

    let config = VisualConfig::default();
    for slot in [
        "window-open",
        "window-close",
        "window-resize",
        "window-movement",
    ] {
        // Sorted, not in declaration order: the registry walks a serde JSON
        // map, which orders its keys. Which properties exist is the contract;
        // the order they arrive in is not.
        let mut values: Vec<String> = config
            .effect_values(slot)
            .unwrap_or_else(|_| panic!("{slot} is a registry effect"))
            .into_iter()
            .map(|(property, _)| property)
            .collect();
        values.sort();
        assert_eq!(
            values,
            vec![
                "bezier-x1",
                "bezier-x2",
                "bezier-y1",
                "bezier-y2",
                "damping-ratio",
                "duration",
                "easing",
                "enabled",
                "kind",
                "stiffness"
            ],
            "{slot} carries every scalar whichever kind it is"
        );
    }

    let mut globals: Vec<String> = config
        .effect_values("window-animations")
        .expect("window-animations is a registry effect")
        .into_iter()
        .map(|(property, _)| property)
        .collect();
    globals.sort();
    assert_eq!(globals, vec!["enabled", "slowdown"]);

    // Every slot carries all six properties whichever `kind` it is, and that is
    // the registry's requirement rather than a modelling choice: a property key
    // is validated against the value already stored, so a shape holding only
    // the active variant's fields would make switching kind unreachable.
    let sprung = config
        .apply_effects(&[
            // Pin the master on so the slot's curve is observable. This test
            // is about the slot's registry shape, not the product default.
            EffectOperation::set("window-animations", [("enabled", EffectValue::Bool(true))]),
            EffectOperation::set(
                "window-open",
                [
                    ("kind", EffectValue::Symbol("spring".into())),
                    ("stiffness", EffectValue::Number(1000.0)),
                ],
            ),
        ])
        .expect("an easing slot accepts spring properties");
    assert!(matches!(
        sprung.window_open.motion(sprung.window_animations),
        MotionSpec::Spring(_)
    ));
    // And the registry still answers about it. This is the case that would
    // break if a slot stored a `MotionSpec` directly: every variant but
    // `Instant` serializes to an object, which the registry cannot represent,
    // so `neomacs-effect-get` would fail for the slot — and
    // `neomacs-effects-apply`, which walks every effect, with it.
    assert!(sprung.effect_values("window-open").is_ok());
}

#[test]
fn the_master_switch_and_a_zero_duration_both_resolve_to_instant() {
    use crate::motion_spec::MotionSpec;

    let off = VisualConfig::default()
        .apply_effects(&[EffectOperation::set(
            "window-animations",
            [("enabled", EffectValue::Bool(false))],
        )])
        .expect("window-animations accepts its own properties");
    assert_eq!(
        off.window_resize.motion(off.window_animations),
        MotionSpec::Instant
    );

    let instant = VisualConfig::default()
        .apply_effects(&[EffectOperation::set(
            "window-open",
            [("duration", EffectValue::Number(0.0))],
        )])
        .expect("window-open accepts a zero duration");
    assert_eq!(
        instant.window_open.motion(instant.window_animations),
        MotionSpec::Instant
    );
}

#[test]
fn default_visual_config_animates_cursor_window_layout_and_buffer_switches() {
    use crate::motion_spec::MotionSpec;

    let config = VisualConfig::default();

    // Cursor motion, the cursor color cycle, and GNU's own cursor blink
    // (which follows `blink-cursor-mode') stay on. Window layout animation
    // and buffer switches ship on. Child frames, scroll, cursor-size, and
    // the decorative gallery stay off.
    assert!(
        config.visual_effects.enabled,
        "neomacs-visual-effects-mode ships on"
    );
    assert!(config.cursor_motion.enabled, "cursor motion stays on");
    assert!(
        config.cursor_blink.enabled,
        "cursor blink keeps GNU's blink-cursor-mode default"
    );
    assert!(
        config.effects.cursor_color_cycle.enabled,
        "the cursor color cycle stays on"
    );
    assert!(
        config.window_animations.enabled,
        "window animations ship on"
    );
    assert!(
        !config.child_frame_animations.enabled,
        "child-frame animations ship disabled through the master switch"
    );
    assert!(!config.cursor_size_transition.enabled);
    assert!(
        config.buffer_transition.enabled,
        "buffer transitions ship on"
    );
    assert!(!config.scroll_transition.enabled);
    assert!(
        !config
            .effects
            .has_enabled_effects_other_than_cursor_color_cycle(),
        "no decorative shader effect besides the cursor color cycle ships on"
    );

    // The flags above are only the control plane; assert the motion the
    // renderer actually receives. Open, resize, and movement run. Close
    // stays off. The four child-frame slots stay instant because their
    // master ships disabled.
    for (label, motion) in [
        (
            "window-open",
            config.window_open.motion(config.window_animations),
        ),
        (
            "window-resize",
            config.window_resize.motion(config.window_animations),
        ),
        (
            "window-movement",
            config.window_movement.motion(config.window_animations),
        ),
    ] {
        assert_ne!(motion, MotionSpec::Instant, "{label} ships animated");
    }
    assert_eq!(
        config.window_close.motion(config.window_animations),
        MotionSpec::Instant,
        "window-close stays off"
    );
    for (label, motion) in [
        (
            "child-frame-open",
            config
                .child_frame_open
                .motion(config.child_frame_animations),
        ),
        (
            "child-frame-close",
            config
                .child_frame_close
                .motion(config.child_frame_animations),
        ),
        (
            "child-frame-movement",
            config
                .child_frame_movement
                .motion(config.child_frame_animations),
        ),
        (
            "child-frame-resize",
            config
                .child_frame_resize
                .motion(config.child_frame_animations),
        ),
    ] {
        assert_eq!(motion, MotionSpec::Instant, "{label} ships instant");
    }
}

#[test]
fn visual_effects_off_projects_a_plain_snapshot_without_forgetting_the_request() {
    use crate::motion_spec::MotionSpec;

    let mut requested = VisualConfig::default();
    requested.cursor_motion.enabled = true;
    requested.buffer_transition.enabled = true;
    requested.scroll_transition.enabled = true;
    requested.window_animations.enabled = true;
    requested.child_frame_animations.enabled = true;
    requested.effects.cursor_glow.enabled = true;
    requested.effects.bg_pattern.style = 2;
    requested.effects.mode_line_separator.style = 1;
    requested.effects.scroll_bar.width = 9;
    let blink = requested.cursor_blink.clone();

    let disabled = requested
        .apply_effects(&[EffectOperation::set(
            "visual-effects",
            [("enabled", EffectValue::Bool(false))],
        )])
        .expect("visual-effects is a registry effect");
    assert!(!disabled.visual_effects.enabled);
    assert!(
        disabled.cursor_motion.enabled,
        "the switch stores a flag; it does not erase the other options"
    );
    assert!(disabled.effects.cursor_glow.enabled);

    let plain = disabled.without_visual_effects();
    assert!(!plain.visual_effects.enabled);
    assert!(!plain.cursor_motion.enabled);
    assert!(!plain.cursor_size_transition.enabled);
    assert!(!plain.buffer_transition.enabled);
    assert!(!plain.scroll_transition.enabled);
    assert!(!plain.window_animations.enabled);
    assert!(!plain.child_frame_animations.enabled);
    assert!(!plain.effects.cursor_color_cycle.enabled);
    assert!(!plain.effects.cursor_glow.enabled);
    assert_eq!(plain.effects.bg_pattern.style, 0);
    assert_eq!(plain.effects.mode_line_separator.style, 0);
    assert_eq!(plain.effects.scroll_bar.width, 9);
    assert_eq!(plain.cursor_blink, blink);
    assert_eq!(
        plain.window_resize.motion(plain.window_animations),
        MotionSpec::Instant
    );
    assert_eq!(
        plain.child_frame_open.motion(plain.child_frame_animations),
        MotionSpec::Instant
    );
    assert!(
        disabled.cursor_motion.enabled && disabled.effects.cursor_glow.enabled,
        "projecting the plain snapshot must not mutate the stored request"
    );

    let restored = disabled
        .apply_effects(&[EffectOperation::reset("visual-effects")])
        .expect("reset restores the default");
    assert!(restored.visual_effects.enabled);
    assert!(restored.effects.cursor_glow.enabled);

    let mut value = serde_json::to_value(&VisualConfig::default()).unwrap();
    value.as_object_mut().unwrap().remove("visual_effects");
    let legacy: VisualConfig = serde_json::from_value(value).unwrap();
    assert!(
        legacy.visual_effects.enabled,
        "a snapshot from before the switch existed stays enabled"
    );
}

#[test]
fn partial_json_objects_inherit_struct_defaults_for_missing_fields() {
    let mut value = serde_json::to_value(&VisualConfig::default()).unwrap();
    let root = value.as_object_mut().unwrap();
    root.insert(
        "window_animations".to_owned(),
        serde_json::json!({ "slowdown": 2.0 }),
    );
    root.insert(
        "buffer_transition".to_owned(),
        serde_json::json!({ "effect": "slide" }),
    );
    root.insert("visual_effects".to_owned(), serde_json::json!({}));
    root.insert(
        "child_frame_animations".to_owned(),
        serde_json::json!({ "slowdown": 1.5 }),
    );
    root.insert("cursor_blink".to_owned(), serde_json::json!({}));

    let parsed: VisualConfig = serde_json::from_value(value).unwrap();
    assert!(
        parsed.window_animations.enabled,
        "window_animations.enabled must inherit Default::default() (true) when omitted"
    );
    assert_eq!(parsed.window_animations.slowdown, 2.0);
    assert!(
        parsed.buffer_transition.enabled,
        "buffer_transition.enabled must inherit Default::default() (true) when omitted"
    );
    assert_eq!(parsed.buffer_transition.effect, TransitionEffect::Slide);
    assert!(
        parsed.visual_effects.enabled,
        "visual_effects.enabled must inherit Default::default() (true) when omitted"
    );
    assert!(
        !parsed.child_frame_animations.enabled,
        "child_frame_animations.enabled must inherit Default::default() (false) when omitted"
    );
    assert_eq!(parsed.child_frame_animations.slowdown, 1.5);
    assert!(
        parsed.cursor_blink.enabled,
        "cursor_blink.enabled must inherit Default::default() (true) when omitted"
    );
}

#[test]
fn every_effect_publishes_a_schema_for_every_property_it_accepts() {
    // The schema is emitted from the same declaration that defines the fields,
    // so it cannot list a property the struct lacks. What it *can* do is fall
    // out of step with what the registry actually accepts, which is what this
    // checks: for a sample of effects, the published property names are exactly
    // the ones `effect_values` reports.
    let config = VisualConfig::default();
    for (effect, schema) in [
        // Macro-declared gallery effects...
        ("cursor-glow", CursorGlowConfig::PROPERTIES),
        ("accent-strip", AccentStripConfig::PROPERTIES),
        ("argyle-pattern", ArgylePatternConfig::PROPERTIES),
        // ...and the hand-written behavioural slots, which publish the same
        // way but through `effect_schema!` because their defaults differ per
        // instance. These are the ones a user actually tunes, so a drift here
        // matters more than in the gallery.
        (
            "window-resize",
            crate::window_animation::WindowAnimation::PROPERTIES,
        ),
        (
            "window-animations",
            crate::window_animation::WindowAnimationsConfig::PROPERTIES,
        ),
        (
            "cursor-blink",
            crate::visual_config::CursorBlinkConfig::PROPERTIES,
        ),
        (
            "cursor-motion",
            crate::visual_config::CursorMotionConfig::PROPERTIES,
        ),
        (
            "buffer-transition",
            crate::visual_config::BufferTransitionConfig::PROPERTIES,
        ),
        (
            "scroll-transition",
            crate::visual_config::ScrollTransitionConfig::PROPERTIES,
        ),
    ] {
        let mut published: Vec<String> = schema
            .iter()
            .map(|property| property.property.replace('_', "-"))
            .collect();
        published.sort();
        let mut accepted: Vec<String> = config
            .effect_values(effect)
            .unwrap_or_else(|_| panic!("{effect} is a registry effect"))
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        accepted.sort();
        assert_eq!(published, accepted, "schema drifted for {effect}");
    }
}

#[test]
fn number_property_kinds_match_the_rules_that_enforce_them() {
    use crate::effect_command::kind_for_number_property;
    use crate::effect_config::PropertyKind;

    // `kind_for_number_property` is what a widget is built from;
    // `value_for_target` is what actually clamps an incoming value. They are
    // separate code because one is `const` and the other is not, so a widget
    // could promise a range the registry does not enforce — or worse, not
    // promise one it does, and silently clamp a user's value underneath them.
    assert_eq!(
        kind_for_number_property("opacity"),
        PropertyKind::UnitInterval
    );
    assert_eq!(
        kind_for_number_property("glow_opacity"),
        PropertyKind::UnitInterval,
        "the rule is `contains`, not equality"
    );
    assert_eq!(
        kind_for_number_property("dim_pct"),
        PropertyKind::Percentage
    );
    assert_eq!(kind_for_number_property("radius"), PropertyKind::Number);

    // And the refinement is applied where a schema is read.
    let glow = CursorGlowConfig::PROPERTIES
        .iter()
        .find(|property| property.property == "opacity")
        .expect("cursor-glow has an opacity");
    assert_eq!(glow.kind, PropertyKind::Number, "unrefined, from the type");
    assert_eq!(
        glow.refined().kind,
        PropertyKind::UnitInterval,
        "refined, from the name"
    );
}

#[test]
fn every_symbol_property_offers_names_the_registry_accepts() {
    use crate::effect_config::PropertyKind;

    // A symbol property's menu is built from `VariantNames`, and the registry
    // validates against serde's names. Those come from different attributes —
    // `strum(serialize_all)` and `serde(rename_all)` — so an enum can publish
    // `Easing` while the registry only accepts `easing`, and the user picks a
    // value from a menu that is then refused. `MotionKind` shipped exactly that
    // for one commit.
    //
    // Checked by round-tripping every published name through `apply_effects`,
    // which is the path a customization `:set` will take.
    let config = VisualConfig::default();
    for effect in config.effect_names() {
        let Some(schema) = crate::effect_config::schema_for(&effect) else {
            continue;
        };
        for property in schema {
            let PropertyKind::Symbol(allowed) = property.refined().kind else {
                continue;
            };
            let lisp_name = property.property.replace('_', "-");
            for name in allowed {
                assert!(
                    config
                        .apply_effects(&[EffectOperation::set(
                            effect.as_str(),
                            [(lisp_name.as_str(), EffectValue::Symbol((*name).into()))],
                        )])
                        .is_ok(),
                    "`{effect}` offers `{lisp_name} = {name}` but the registry refuses it"
                );
            }
        }
    }
}

#[test]
fn every_transition_easing_name_round_trips() {
    use crate::TransitionEasing;
    use strum::VariantNames;

    // The widget offers these names; the parser must accept every one, or a
    // user picks a value from a menu and the registry rejects it. `VARIANTS`
    // comes straight from the enum, so a new easing joins the menu without
    // anyone remembering to add it — and this proves the menu is parseable.
    for name in <TransitionEasing as VariantNames>::VARIANTS {
        let parsed = TransitionEasing::from_str(name);
        let back: &'static str = parsed.into();
        assert_eq!(
            back, *name,
            "`{name}` did not round-trip; the published list has drifted from the enum"
        );
    }
}

#[test]
fn every_effect_name_has_a_schema_covering_exactly_its_properties() {
    // The one guarantee that makes a hand-maintained lookup table safe. Every
    // effect the registry will answer about must publish a schema, and that
    // schema must name exactly the properties the registry accepts — no more,
    // no fewer. A customization widget is built from this, so a missing entry
    // is an effect nobody can configure and a stale one is a widget for a
    // property that does not exist.
    let config = VisualConfig::default();
    let mut missing = Vec::new();
    for effect in config.effect_names() {
        let Some(schema) = crate::effect_config::schema_for(&effect) else {
            missing.push(effect);
            continue;
        };
        let mut published: Vec<String> = schema
            .iter()
            .map(|property| property.property.replace('_', "-"))
            .collect();
        published.sort();
        let mut accepted: Vec<String> = config
            .effect_values(&effect)
            .expect("a named effect answers")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        accepted.sort();
        assert_eq!(published, accepted, "schema drifted for `{effect}`");
    }
    assert!(
        missing.is_empty(),
        "these effects publish no schema, so nothing can build a widget for \
         them: {missing:?}"
    );
}

#[test]
fn effect_command_applies_and_reads_typed_without_serde_json_round_trip_21244() {
    let source = include_str!("../../effect_command.rs");
    assert!(
        !source.contains("serde_json"),
        "effect_command.rs must mutate and read VisualConfig/EffectsConfig via typed dispatch, not serde_json"
    );

    let baseline = VisualConfig::default();
    let updated = baseline
        .apply_effects(&[EffectOperation::set(
            "cursor-blink",
            [
                ("enabled", EffectValue::Bool(false)),
                ("interval", EffectValue::Number(0.75)),
            ],
        )])
        .expect("typed cursor-blink update");
    assert!(!updated.cursor_blink.enabled);
    assert_eq!(updated.cursor_blink.interval, Duration::from_millis(750));
    let reset = updated
        .apply_effects(&[EffectOperation::reset("cursor-blink")])
        .expect("typed cursor-blink reset");
    assert_eq!(reset, baseline);
}
