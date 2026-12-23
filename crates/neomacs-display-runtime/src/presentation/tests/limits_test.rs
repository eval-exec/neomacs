use super::*;

#[test]
fn fractional_popup_limit_survives_integer_wayland_round_trip() {
    let scale = 1.5;
    let logical = logical_limit(16_384, scale).round();
    assert_eq!((logical * scale).round(), 16_383.0);
    assert_eq!(logical_limit(16_384, 2.0), 8192.0);
}

#[test]
fn physical_popup_size_stays_valid_after_scale_changes() {
    assert_eq!(surface_size(16_385, 39, 16_384), (16_384, 39));
    assert_eq!(surface_size(0, 9000, 8192), (1, 8192));
}
