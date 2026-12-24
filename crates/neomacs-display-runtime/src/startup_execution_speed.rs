//! Keep a GUI start at full execution speed until its first frame.
//!
//! Windows infers a process's Quality of Service from its windows. "In
//! Focus" is High; a process with no visible window gets a low level, which
//! on a hybrid CPU means the efficient cores
//! (<https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service>).
//! A GUI start has no window until Lisp's `x-create-frame` asks for one, so
//! loading the dump and running the init files were classified as
//! background work. Launched from the Start menu on a Ryzen AI 9 HX 370,
//! Lisp init took twice as long as with power throttling turned off.
//!
//! [`StartupExecutionSpeed::claim`] turns execution-speed throttling off for
//! the process, the documented HighQoS request. Dropping the claim hands the
//! decision back to the system, which by then classifies the process by its
//! own window
//! (<https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation>).
//! Other platforms have no such inference to correct, and the claim is
//! never granted there.

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether a claim is alive. Throttling is process-wide state, so two claims
/// would let the first drop end the second's scope.
static CLAIMED: AtomicBool = AtomicBool::new(false);

/// The process runs unthrottled while this value lives.
#[derive(Debug)]
#[must_use = "dropping the claim hands execution speed back to the system at once"]
pub struct StartupExecutionSpeed {
    _claimed: (),
}

impl StartupExecutionSpeed {
    /// Turn execution-speed throttling off for the process. `None` when a
    /// claim is already alive, when the system refuses, or on a platform
    /// without the policy.
    pub fn claim() -> Option<Self> {
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return None;
        }
        match platform::set(platform::Throttling::Off) {
            Ok(()) => Some(Self { _claimed: () }),
            Err(error) => {
                CLAIMED.store(false, Ordering::Release);
                tracing::debug!(%error, "startup runs with the system's execution-speed policy");
                None
            }
        }
    }
}

impl Drop for StartupExecutionSpeed {
    fn drop(&mut self) {
        if let Err(error) = platform::set(platform::Throttling::SystemManaged) {
            tracing::warn!(%error, "execution-speed throttling stays off after startup");
        }
        CLAIMED.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
mod platform {
    use std::io;

    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };

    /// The two states this module moves the process between.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum Throttling {
        /// HighQoS: the process controls execution speed and turns it off.
        Off,
        /// The system infers the level again.
        SystemManaged,
    }

    impl Throttling {
        pub(super) fn state(self) -> PROCESS_POWER_THROTTLING_STATE {
            let control_mask = match self {
                Self::Off => PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                Self::SystemManaged => 0,
            };
            PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: control_mask,
                StateMask: 0,
            }
        }
    }

    pub(super) fn set(throttling: Throttling) -> io::Result<()> {
        let state = throttling.state();
        // SAFETY: the pseudo handle names this process and carries
        // PROCESS_SET_INFORMATION; `state` is a live
        // PROCESS_POWER_THROTTLING_STATE, the structure this class requires,
        // and the size passed is its size.
        let ok = unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum Throttling {
        Off,
        SystemManaged,
    }

    pub(super) fn set(throttling: Throttling) -> io::Result<()> {
        match throttling {
            Throttling::Off => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no process-wide execution-speed policy on this platform",
            )),
            Throttling::SystemManaged => Ok(()),
        }
    }
}

#[cfg(test)]
#[path = "startup_execution_speed/tests/startup_execution_speed_test.rs"]
mod tests;
