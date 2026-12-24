use super::*;

#[cfg(windows)]
fn current_state() -> windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_STATE {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    };
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    // SAFETY: `state` is a live PROCESS_POWER_THROTTLING_STATE of the size
    // passed, and the pseudo handle names this process.
    let ok = unsafe {
        GetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw mut state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    assert_ne!(
        ok,
        0,
        "read the power throttling state: {}",
        std::io::Error::last_os_error()
    );
    state
}

/// The claim is the documented HighQoS request, and its drop the documented
/// reset to the system-managed policy.
#[cfg(windows)]
#[test]
fn a_claim_turns_execution_speed_throttling_off_until_it_drops() {
    use windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;

    let claim = StartupExecutionSpeed::claim().expect("Windows grants the claim");
    let state = current_state();
    assert_eq!(state.ControlMask, PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
    assert_eq!(state.StateMask, 0);

    drop(claim);
    let state = current_state();
    assert_eq!(state.ControlMask, 0, "the system manages throttling again");
    assert_eq!(state.StateMask, 0);
}

/// Throttling is process-wide, so a second claim would let the first drop
/// end the second's scope.
#[cfg(windows)]
#[test]
fn only_one_claim_is_alive_at_a_time() {
    let first = StartupExecutionSpeed::claim().expect("Windows grants the claim");
    assert!(StartupExecutionSpeed::claim().is_none());

    drop(first);
    assert!(
        StartupExecutionSpeed::claim().is_some(),
        "a dropped claim can be taken again"
    );
}

#[cfg(not(windows))]
#[test]
fn no_claim_is_granted_without_the_policy() {
    assert!(StartupExecutionSpeed::claim().is_none());
    assert!(
        StartupExecutionSpeed::claim().is_none(),
        "a refused claim leaves nothing held"
    );
}
