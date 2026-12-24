//! GNU `posix_spawn` driver for pipe children on Linux glibc and macOS.

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;

use neovm_eval::emacs_core::eval::data::process_spawn::SpawnedChild;

use super::{
    LaunchPolicy, PlatformSpawnError, PreparedIo, SessionPolicy, SignalMaskPolicy, SlotAction,
    SpawnError, UnixLaunch, finish_spawn,
};

std::cfg_select! {
    target_os = "macos" => {
        mod platform {
            use std::sync::OnceLock;

            // From macOS SDK `<sys/spawn.h>` (available since macOS 10.15); not
            // yet exposed by Rust's `libc` crate on Apple targets.
            pub(super) const POSIX_SPAWN_SETSID_FLAG: libc::c_int = 0x0400;

            type AddChdirFn = unsafe extern "C" fn(
                *mut libc::posix_spawn_file_actions_t,
                *const libc::c_char,
            ) -> libc::c_int;

            // SAFETY: `AddChdirFn` is an `extern "C"` function-pointer type.
            unsafe impl crate::emacs_core::foreign_fn::ForeignFnAbi for AddChdirFn {}

            unsafe extern "C" {
                // `<spawn.h>` (macOS 10.15+, deprecated in macOS 26.0 in favor of
                // standardized `posix_spawn_file_actions_addchdir`).
                fn posix_spawn_file_actions_addchdir_np(
                    file_actions: *mut libc::posix_spawn_file_actions_t,
                    path: *const libc::c_char,
                ) -> libc::c_int;
            }

            static ADDCHDIR: OnceLock<AddChdirFn> = OnceLock::new();

            pub(super) unsafe fn addchdir(
                file_actions: *mut libc::posix_spawn_file_actions_t,
                path: *const libc::c_char,
            ) -> libc::c_int {
                let func = *ADDCHDIR.get_or_init(|| {
                    // Prefer the POSIX.1-2024 `posix_spawn_file_actions_addchdir`
                    // symbol when present (macOS 26+), falling back to `_np` on
                    // macOS 10.15–25.
                    // SAFETY: macOS 26+ `<spawn.h>` declares the same signature as
                    // `AddChdirFn`; older releases define no such symbol.
                    (unsafe {
                        crate::emacs_core::foreign_fn::dlsym_default::<AddChdirFn>(
                            c"posix_spawn_file_actions_addchdir",
                        )
                    })
                    .unwrap_or(posix_spawn_file_actions_addchdir_np)
                });
                // SAFETY: caller guarantees `file_actions` is initialized and
                // `path` is a valid NUL-terminated C string.
                unsafe { func(file_actions, path) }
            }
        }
    }
    all(target_os = "linux", target_env = "gnu") => {
        mod platform {
            pub(super) const POSIX_SPAWN_SETSID_FLAG: libc::c_int =
                libc::POSIX_SPAWN_SETSID as libc::c_int;

            pub(super) unsafe fn addchdir(
                file_actions: *mut libc::posix_spawn_file_actions_t,
                path: *const libc::c_char,
            ) -> libc::c_int {
                // SAFETY: caller guarantees `file_actions` is initialized and
                // `path` is a valid NUL-terminated C string.
                unsafe { libc::posix_spawn_file_actions_addchdir_np(file_actions, path) }
            }
        }
    }
}

pub(super) struct PosixSpawnPlan(UnixLaunch);

impl PosixSpawnPlan {
    pub(super) fn new(launch: UnixLaunch) -> Result<Self, SpawnError> {
        match launch.io {
            PreparedIo::Pipes(_) => {}
            PreparedIo::Pty(_) => {
                return Err(SpawnError::Platform(PlatformSpawnError::Unsupported {
                    feature: "posix_spawn cannot attach a pseudoterminal",
                }));
            }
        }
        let SessionPolicy::NewSession = launch.policy.session;
        Ok(Self(launch))
    }

    pub(super) fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        spawn(self.0)
    }
}

struct FileActions(libc::posix_spawn_file_actions_t);

impl FileActions {
    fn new() -> io::Result<Self> {
        let mut actions = std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
        // SAFETY: `init` fully initializes the out-pointer on success.
        check(unsafe { libc::posix_spawn_file_actions_init(actions.as_mut_ptr()) })?;
        // SAFETY: initialized just above.
        Ok(Self(unsafe { actions.assume_init() }))
    }

    fn apply(&mut self, target: RawFd, action: SlotAction) -> io::Result<()> {
        match action {
            SlotAction::Inherit => Ok(()),
            SlotAction::Null => {
                let flags = if target == libc::STDIN_FILENO {
                    libc::O_RDONLY
                } else {
                    libc::O_WRONLY
                };
                // SAFETY: `/dev/null` is NUL-terminated and `self.0` is
                // an initialized actions object.
                check(unsafe {
                    libc::posix_spawn_file_actions_addopen(
                        &mut self.0,
                        target,
                        c"/dev/null".as_ptr(),
                        flags,
                        0,
                    )
                })
            }
            // SAFETY: plain FFI on an initialized actions object;
            // `ensure_fd_above_stdio` guarantees `source > STDERR_FILENO`.
            SlotAction::Dup(source) => check(unsafe {
                libc::posix_spawn_file_actions_adddup2(&mut self.0, source, target)
            }),
        }
    }

    fn chdir(&mut self, dir: &CString) -> io::Result<()> {
        // SAFETY: `dir` is a valid NUL-terminated C string that outlives
        // the spawn.
        check(unsafe { platform::addchdir(&mut self.0, dir.as_ptr()) })
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: initialized in `new`; destroyed exactly once here.
        unsafe {
            libc::posix_spawn_file_actions_destroy(&mut self.0);
        }
    }
}

struct Attributes(libc::posix_spawnattr_t);

impl Attributes {
    fn from_policy(policy: &LaunchPolicy) -> io::Result<Self> {
        let mut attributes = std::mem::MaybeUninit::<libc::posix_spawnattr_t>::uninit();
        // SAFETY: `init` fully initializes the out-pointer on success.
        check(unsafe { libc::posix_spawnattr_init(attributes.as_mut_ptr()) })?;
        // SAFETY: initialized just above.
        let mut this = Self(unsafe { attributes.assume_init() });

        let mut flags: libc::c_int = 0;
        let SessionPolicy::NewSession = policy.session;
        flags |= platform::POSIX_SPAWN_SETSID_FLAG;
        let signals = policy.signals;
        if !signals.reset_to_default.is_empty() {
            flags |= libc::POSIX_SPAWN_SETSIGDEF;
        }
        if matches!(signals.mask, SignalMaskPolicy::Clear) {
            flags |= libc::POSIX_SPAWN_SETSIGMASK;
        }
        // SAFETY: FFI on an initialized attributes object.
        check(unsafe { libc::posix_spawnattr_setflags(&mut this.0, flags as libc::c_short) })?;

        let mut defaults = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: sigemptyset/sigaddset initialize valid pointers.
        unsafe {
            libc::sigemptyset(defaults.as_mut_ptr());
            for &signal in signals.reset_to_default {
                libc::sigaddset(defaults.as_mut_ptr(), signal);
            }
            libc::sigemptyset(empty.as_mut_ptr());
        }
        if flags & libc::POSIX_SPAWN_SETSIGDEF != 0 {
            // SAFETY: `defaults` initialized; attributes live here.
            check(unsafe { libc::posix_spawnattr_setsigdefault(&mut this.0, defaults.as_ptr()) })?;
        }
        if flags & libc::POSIX_SPAWN_SETSIGMASK != 0 {
            // SAFETY: `empty` initialized; sets the child's signal mask.
            check(unsafe { libc::posix_spawnattr_setsigmask(&mut this.0, empty.as_ptr()) })?;
        }
        Ok(this)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized in `from_policy`; destroyed exactly once.
        unsafe {
            libc::posix_spawnattr_destroy(&mut self.0);
        }
    }
}

fn check(code: libc::c_int) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

fn spawn(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
    let UnixLaunch { exec, io, policy } = launch;
    let PreparedIo::Pipes(slots) = &io else {
        return Err(SpawnError::Platform(PlatformSpawnError::Unsupported {
            feature: "posix_spawn cannot attach a pseudoterminal",
        }));
    };
    let mut actions = FileActions::new().map_err(SpawnError::from)?;
    actions
        .apply(libc::STDIN_FILENO, slots.stdin.action)
        .map_err(SpawnError::from)?;
    actions
        .apply(libc::STDOUT_FILENO, slots.stdout.action)
        .map_err(SpawnError::from)?;
    actions
        .apply(libc::STDERR_FILENO, slots.stderr.action)
        .map_err(SpawnError::from)?;
    if let Some(cwd) = &exec.cwd {
        actions.chdir(cwd).map_err(SpawnError::from)?;
    }
    let attributes = Attributes::from_policy(&policy).map_err(SpawnError::from)?;

    let mut pid: libc::pid_t = 0;
    let spawn_guard = crate::emacs_core::cloexec_pipe::spawn_guard();
    // SAFETY: every pointer refers to NUL-terminated strings or
    // NULL-terminated arrays that outlive the call; actions and attributes
    // are initialized; `exec.program` is an absolute resolved path.
    let code = unsafe {
        libc::posix_spawn(
            &mut pid,
            exec.program.as_ptr(),
            &actions.0,
            &attributes.0,
            exec.argv.as_ptr(),
            exec.envp.as_ptr(),
        )
    };
    spawn_guard.release();
    check(code).map_err(SpawnError::from)?;
    drop(attributes);
    drop(actions);
    finish_spawn(pid, io)
}
