use super::*;
use crate::motion_spec::MotionSpec;

#[test]
fn the_window_animation_master_ships_off_and_enables_as_one_spring() {
    let defaults = WindowAnimationsConfig::default();
    assert!(!defaults.enabled, "window animations ship off");
    assert_eq!(defaults.motion(), MotionSpec::Instant);
    assert!((defaults.damping_ratio - 1.0).abs() < 1e-6);
    assert_eq!(defaults.stiffness, 800);
    let on = WindowAnimationsConfig {
        enabled: true,
        ..defaults
    };
    let MotionSpec::Spring(spec) = on.motion() else {
        panic!("the layout motion is a spring once enabled");
    };
    assert!((spec.damping.get() - 1.0).abs() < 1e-6, "critically damped");
    assert!((spec.omega.get() - 28.284_271).abs() < 1e-3);
}

#[test]
fn niri_stiffness_translates_to_our_angular_frequency_by_a_square_root() {
    // niri fixes mass at 1 and uses omega0 = sqrt(stiffness / mass); its
    // damping_ratio is our damping verbatim. If this drifts, the layout spring
    // means something other than what niri's docs say it does.
    let defaults = WindowAnimationsConfig::default();
    assert!((defaults.omega() - 800f32.sqrt()).abs() < 1e-4);
    assert!((defaults.omega() - 28.284_271).abs() < 1e-3);
}

#[test]
fn slowdown_divides_omega() {
    // Exact rather than approximate. omega appears in the spring solution only
    // ever multiplied by t, so dividing it is the same motion played slower --
    // which is the whole reason a spring can be watched at all.
    let slow = WindowAnimationsConfig {
        enabled: true,
        slowdown: 10.0,
        ..WindowAnimationsConfig::default()
    };
    let MotionSpec::Spring(spec) = slow.motion() else {
        panic!("still a spring");
    };
    assert!((spec.omega.get() - 28.284_271 / 10.0).abs() < 1e-3);
    assert!((spec.damping.get() - 1.0).abs() < 1e-6);
}

#[test]
fn a_disabled_master_resolves_to_instant() {
    // Instant is what makes disabling free: a caller holding it builds no
    // motion and takes no offscreen composition.
    let off = WindowAnimationsConfig {
        enabled: false,
        ..WindowAnimationsConfig::default()
    };
    assert_eq!(off.motion(), MotionSpec::Instant);
}

#[test]
fn out_of_range_taste_parameters_are_clamped_not_rejected() {
    // `apply_effects` is all-or-nothing and `neomacs-effects` is a defcustom
    // whose `:set` calls it, so rejecting one value silently reverts the user's
    // whole profile. Clamping still produces a watchable animation.
    let wild = WindowAnimationsConfig {
        enabled: true,
        damping_ratio: 1e9,
        stiffness: 0,
        ..WindowAnimationsConfig::default()
    };
    let MotionSpec::Spring(spec) = wild.motion() else {
        panic!("clamped, not dropped");
    };
    assert!((spec.damping.get() - 10.0).abs() < 1e-6, "damping clamped");
    assert!(spec.omega.get() > 0.0, "stiffness floored to 1");

    let nan = WindowAnimationsConfig {
        enabled: true,
        damping_ratio: f32::NAN,
        ..WindowAnimationsConfig::default()
    };
    let MotionSpec::Spring(spec) = nan.motion() else {
        panic!("NaN falls back rather than propagating");
    };
    assert!((spec.damping.get() - 1.0).abs() < 1e-6);

    let wild_slowdown = WindowAnimationsConfig {
        enabled: true,
        slowdown: f32::INFINITY,
        ..WindowAnimationsConfig::default()
    };
    let MotionSpec::Spring(spec) = wild_slowdown.motion() else {
        panic!("a non-finite slowdown falls back to 1");
    };
    assert!((spec.omega.get() - 28.284_271).abs() < 1e-3);
}
