use super::*;

fn service() -> FontMetricsService {
    crate::font::metrics::test_catalog::metrics_service()
}

#[test]
fn a_terminal_frame_never_sees_the_service() {
    let mut slot = FontServiceSlot::active(service());
    let transition = slot.enter(DisplayRowMeasurementMode::LogicalCells);
    assert_eq!(transition, SlotTransition::Withheld);
    assert!(!slot.frame_fonts().is_some());
    assert!(slot.visible().is_none());
    assert!(!slot.is_visible());
    // Process-wide configuration and cache pruning still reach the withheld service.
    assert!(slot.owned().is_some());
    assert!(slot.owned_mut().is_some());
    slot.leave(transition);
    assert!(slot.is_visible());
    assert!(slot.frame_fonts().is_some());
}

#[test]
fn a_window_system_frame_inside_a_terminal_pass_sees_the_service_then_returns_it() {
    let mut slot = FontServiceSlot::active(service());
    let terminal = slot.enter(DisplayRowMeasurementMode::LogicalCells);
    let window_system = slot.enter(DisplayRowMeasurementMode::ConcreteFont);
    assert_eq!(window_system, SlotTransition::Revealed);
    assert!(slot.frame_fonts().is_some());
    slot.leave(window_system);
    assert!(
        !slot.frame_fonts().is_some(),
        "the terminal pass resumes withheld"
    );
    slot.leave(terminal);
    assert!(slot.is_visible());
}

#[test]
fn a_process_without_fonts_stays_in_cells_for_every_frame() {
    let mut slot = FontServiceSlot::Absent;
    for access in [
        DisplayRowMeasurementMode::ConcreteFont,
        DisplayRowMeasurementMode::LogicalCells,
    ] {
        let transition = slot.enter(access);
        assert_eq!(transition, SlotTransition::Unchanged);
        assert!(!slot.frame_fonts().is_some());
        slot.leave(transition);
    }
    assert!(slot.is_absent());
}

#[test]
fn installing_during_a_terminal_pass_keeps_the_service_withheld() {
    let mut slot = FontServiceSlot::active(service());
    let transition = slot.enter(DisplayRowMeasurementMode::LogicalCells);
    slot.install(service());
    assert!(!slot.frame_fonts().is_some());
    slot.leave(transition);
    assert!(slot.frame_fonts().is_some());
}
