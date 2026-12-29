use super::*;
use neomacs_display_protocol::frame_time::observe_platform_now;
use std::time::Duration;

const MS: fn(u64) -> Duration = Duration::from_millis;

fn sample(origin: EventTime, at: u64) -> FrameSample {
    FrameSample::new(origin.plus(MS(at)), MS(10))
}

#[test]
fn the_time_runs_from_the_first_frame_that_shows_the_flash() {
    for (flash, duration) in [(BellFlash::X11, 150), (BellFlash::Pgtk, 50)] {
        let origin = observe_platform_now();
        let mut state = BellFlashState::default();
        assert!(!state.is_on());
        state.request(flash);
        // A frame that comes late still shows it.
        state.advance(sample(origin, 1000));
        assert!(state.is_on(), "{flash:?}");
        state.advance(sample(origin, 1000 + duration - 1));
        assert!(state.is_on(), "{flash:?}");
        state.advance(sample(origin, 1000 + duration));
        assert_eq!(state, BellFlashState::Off, "{flash:?}");
    }
}

#[test]
fn a_second_bell_starts_the_time_again() {
    let origin = observe_platform_now();
    let mut state = BellFlashState::default();
    state.request(BellFlash::Pgtk);
    state.advance(sample(origin, 0));
    state.request(BellFlash::Pgtk);
    state.advance(sample(origin, 40));
    state.advance(sample(origin, 80));
    assert!(state.is_on());
    state.advance(sample(origin, 90));
    assert!(!state.is_on());
}

#[test]
fn input_ends_the_x11_flash_once_it_was_shown() {
    let origin = observe_platform_now();
    let mut state = BellFlashState::default();
    state.request(BellFlash::X11);
    assert!(!state.note_input(), "no frame has shown it yet");
    state.advance(sample(origin, 0));
    assert!(state.note_input());
    assert!(!state.is_on());
    assert!(!state.note_input());

    state.request(BellFlash::Pgtk);
    state.advance(sample(origin, 0));
    assert!(!state.note_input(), "pgtk waits for its timer");
    assert!(state.is_on());
}
