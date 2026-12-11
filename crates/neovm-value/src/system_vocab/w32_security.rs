//! Safe-facing Windows security identity queries.
//!
//! Windows exposes file and process ownership as SIDs.  GNU Emacs maps the
//! final SID sub-authority (the RID) into its numeric uid/gid fields.  Keep the
//! necessary FFI and variable-sized, aligned buffers in this module so callers
//! cannot accidentally mix raw SID pointers with ordinary Rust ownership.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_TOKEN, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID,
};
#[cfg(any(test, feature = "test-support"))]
use windows_sys::Win32::Security::SE_PRIVILEGE_REMOVED;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, GROUP_SECURITY_INFORMATION, GetFileSecurityW,
    GetSecurityDescriptorGroup, GetSecurityDescriptorOwner, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, ImpersonateSelf, IsValidSid, LUID_AND_ATTRIBUTES,
    LookupAccountSidW, LookupPrivilegeValueW, OWNER_SECURITY_INFORMATION, PSID, RevertToSelf,
    SE_PRIVILEGE_ENABLED, SID_NAME_USE, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIMARY_GROUP, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenPrimaryGroup, TokenUser,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Principal {
    pub id: i64,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ownership {
    pub user: Principal,
    pub group: Principal,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `OwnedHandle` is constructed only from a successful
        // `OpenProcessToken` or `OpenThreadToken` call and owns that handle
        // exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Per-thread impersonation. `*const ()` keeps this `!Send`: `RevertToSelf`
/// must run on the thread that called `ImpersonateSelf`.
struct ImpersonationGuard {
    _thread: std::marker::PhantomData<*const ()>,
}

impl ImpersonationGuard {
    fn new() -> Self {
        Self {
            _thread: std::marker::PhantomData,
        }
    }
}

const _: fn() = || {
    trait AmbiguousIfSend<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    struct IfSend;
    impl<T: ?Sized + Send> AmbiguousIfSend<IfSend> for T {}
    let _ = <ImpersonationGuard as AmbiguousIfSend<_>>::some_item;
};

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: `ImpersonationGuard` is constructed only after a successful
        // `ImpersonateSelf(SecurityImpersonation)` call on this thread.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

/// RAII guard holding one thread-scoped Win32 privilege enabled, matching GNU
/// Emacs 31.1 `enable_privilege` / `restore_privilege` / `revert_to_self`
/// (`src/w32.c:1237-1242, 7307-7362`).
///
/// Field drop order is significant: `Drop::drop` restores `previous` through
/// `token` first, then `token` closes via `OwnedHandle`, then `_impersonation`
/// (if this guard impersonated self) calls `RevertToSelf()`.
///
/// Module-private. The only privilege window a caller can enter is
/// [`create_symbolic_link_with_privilege`].
struct ThreadPrivilegeGuard {
    token: OwnedHandle,
    previous: TOKEN_PRIVILEGES,
    _impersonation: Option<ImpersonationGuard>,
}

impl Drop for ThreadPrivilegeGuard {
    fn drop(&mut self) {
        // SAFETY: `self.token.0` is a valid thread token opened with
        // `TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES`, and `self.previous` was
        // populated by the prior `AdjustTokenPrivileges` call.
        unsafe {
            let _ = AdjustTokenPrivileges(
                self.token.0,
                0,
                &self.previous,
                std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
}

/// Enable `privilege_name` on the current thread's token (impersonating self
/// when the thread has no token yet), returning an RAII guard that restores the
/// previous state and reverts impersonation on drop.
///
/// On failure returns the Win32 `GetLastError()` code (e.g.
/// `ERROR_NOT_ALL_ASSIGNED` = 1300 when the account does not hold the
/// privilege), matching GNU `src/w32.c:7307-7341`.
fn try_enable_thread_privilege(privilege_name: &str) -> Result<ThreadPrivilegeGuard, u32> {
    if privilege_name.contains('\0') {
        return Err(ERROR_INVALID_PARAMETER);
    }

    let access = TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES;
    // SAFETY: `GetCurrentThread()` returns a pseudo-handle valid for the
    // calling thread.
    let thread = unsafe { GetCurrentThread() };
    let mut raw_token: HANDLE = std::ptr::null_mut();
    let mut impersonation = None;

    // SAFETY: `thread` is the current thread pseudo-handle and `raw_token` is a
    // valid out-pointer.
    let mut opened = unsafe { OpenThreadToken(thread, access, 0, &mut raw_token) };
    if opened == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        let err = super::privilege_window::thread_last_error();
        if err == ERROR_NO_TOKEN {
            // SAFETY: `SecurityImpersonation` is a valid impersonation level.
            if unsafe { ImpersonateSelf(SecurityImpersonation) } != 0 {
                impersonation = Some(ImpersonationGuard::new());
                // SAFETY: `thread` is the current thread pseudo-handle and
                // `raw_token` is a valid out-pointer.
                opened = unsafe { OpenThreadToken(thread, access, 0, &mut raw_token) };
            } else {
                // SAFETY: `GetLastError` reads the calling thread's last-error slot.
                return Err(super::privilege_window::thread_last_error());
            }
        } else {
            return Err(err);
        }
    }
    if opened == 0 || raw_token.is_null() {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        return Err(super::privilege_window::thread_last_error());
    }
    let token = OwnedHandle(raw_token);

    let wide_name: Vec<u16> = privilege_name.encode_utf16().chain(Some(0)).collect();
    let mut luid = LUID {
        LowPart: 0,
        HighPart: 0,
    };
    // SAFETY: `wide_name` is NUL-terminated UTF-16 and `luid` is writable.
    if unsafe { LookupPrivilegeValueW(std::ptr::null(), wide_name.as_ptr(), &mut luid) } == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        return Err(super::privilege_window::thread_last_error());
    }

    let new_state = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    let mut previous = TOKEN_PRIVILEGES {
        PrivilegeCount: 0,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: LUID {
                LowPart: 0,
                HighPart: 0,
            },
            Attributes: 0,
        }],
    };
    let mut return_len: u32 = 0;
    // SAFETY: `token.0` is an open thread token with `TOKEN_QUERY |
    // TOKEN_ADJUST_PRIVILEGES`, and `new_state`/`previous` are valid
    // single-entry `TOKEN_PRIVILEGES` structs.
    let ok = unsafe {
        AdjustTokenPrivileges(
            token.0,
            0,
            &new_state,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            &mut previous,
            &mut return_len,
        )
    };
    // SAFETY: `GetLastError` reads the calling thread's last-error slot;
    // `AdjustTokenPrivileges` returns non-zero with `ERROR_NOT_ALL_ASSIGNED`
    // when the privilege is absent from the token (GNU `src/w32.c:7334`).
    let last_err = super::privilege_window::thread_last_error();
    if ok == 0 || last_err == ERROR_NOT_ALL_ASSIGNED {
        return Err(last_err);
    }

    Ok(ThreadPrivilegeGuard {
        token,
        previous,
        _impersonation: impersonation,
    })
}

/// Retry `CreateSymbolicLinkW` with `SeCreateSymbolicLinkPrivilege`.
///
/// GNU `create_symbolic_link` (`src/w32.c:1233-1242`) enables the privilege,
/// calls `CreateSymbolicLinkW`, then `restore_privilege` and `revert_to_self`.
/// The caller reads `GetLastError` after that (`src/w32.c:6188-6189`). This
/// function performs that call itself. There is no caller-supplied closure, so
/// code outside this module cannot stash an in-window `GetLastError`.
///
/// A failed enable returns that Win32 code and builds no guard. After a
/// successful enable the error is the post-drop read in
/// [`super::privilege_window::observe_after_privilege_drop`].
pub fn create_symbolic_link_with_privilege(
    link_w: &[u16],
    target_w: &[u16],
    flags: u32,
) -> Result<(), u32> {
    use windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW;

    let guard = try_enable_thread_privilege("SeCreateSymbolicLinkPrivilege")?;
    // SAFETY: both slices are NUL-terminated UTF-16 with no interior NULs,
    // and they stay alive for this call. `CreateSymbolicLinkW` returns a
    // Win32 `BOOLEAN` (`true` on success).
    let created = unsafe { CreateSymbolicLinkW(link_w.as_ptr(), target_w.as_ptr(), flags) };
    super::privilege_window::observe_after_privilege_drop(guard, created, || {
        // SAFETY: the privilege guard has been dropped. This is the
        // post-restore last-error slot GNU reads at `w32.c:6188-6189`.
        // This is the only raw last-error ident in this file.
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    })
}

/// Enable `privilege_name` and restore it before returning.
///
/// `true` means this thread's token holds the privilege. The guard is dropped
/// here, so the privilege is not left enabled. Test-only.
#[cfg(any(test, feature = "test-support"))]
pub fn thread_privilege_available(privilege_name: &str) -> bool {
    try_enable_thread_privilege(privilege_name).is_ok()
}

/// Thread impersonation with `privilege_name` removed from the token.
///
/// Drop reverts the impersonation. While the guard is alive,
/// [`try_enable_thread_privilege`] finds this thread token (no
/// `ERROR_NO_TOKEN`) and enabling the removed privilege returns
/// `ERROR_NOT_ALL_ASSIGNED` (1300).
#[cfg(any(test, feature = "test-support"))]
pub struct DeniedThreadPrivilege {
    _impersonation: ImpersonationGuard,
    /// `*const ()` keeps `RevertToSelf` on the impersonating thread.
    _thread: std::marker::PhantomData<*const ()>,
}

/// `ImpersonateSelf`, then `AdjustTokenPrivileges` with `SE_PRIVILEGE_REMOVED`.
///
/// A token that does not list the privilege still counts as success: the
/// thread token exists, and a later enable fails with `ERROR_NOT_ALL_ASSIGNED`.
/// `ImpersonateSelf` failure returns that Win32 code.
#[cfg(any(test, feature = "test-support"))]
pub fn deny_thread_privilege(privilege_name: &str) -> Result<DeniedThreadPrivilege, u32> {
    if privilege_name.contains('\0') {
        return Err(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: `SecurityImpersonation` is a valid impersonation level.
    if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        return Err(super::privilege_window::thread_last_error());
    }
    let impersonation = ImpersonationGuard::new();
    match remove_privilege_from_current_thread_token(privilege_name) {
        Ok(()) => Ok(DeniedThreadPrivilege {
            _impersonation: impersonation,
            _thread: std::marker::PhantomData,
        }),
        Err(err) => {
            drop(impersonation);
            Err(err)
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
const _: fn() = || {
    trait AmbiguousIfSend<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    struct IfSend;
    impl<T: ?Sized + Send> AmbiguousIfSend<IfSend> for T {}
    let _ = <DeniedThreadPrivilege as AmbiguousIfSend<_>>::some_item;
};

#[cfg(any(test, feature = "test-support"))]
fn remove_privilege_from_current_thread_token(privilege_name: &str) -> Result<(), u32> {
    let access = TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES;
    // SAFETY: `GetCurrentThread()` returns a pseudo-handle valid for the
    // calling thread.
    let thread = unsafe { GetCurrentThread() };
    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: `thread` is the current thread pseudo-handle and `raw_token` is
    // a valid out-pointer. This thread is already impersonating.
    let opened = unsafe { OpenThreadToken(thread, access, 0, &mut raw_token) };
    if opened == 0 || raw_token.is_null() {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        return Err(super::privilege_window::thread_last_error());
    }
    let token = OwnedHandle(raw_token);

    let wide_name: Vec<u16> = privilege_name.encode_utf16().chain(Some(0)).collect();
    let mut luid = LUID {
        LowPart: 0,
        HighPart: 0,
    };
    // SAFETY: `wide_name` is NUL-terminated UTF-16 and `luid` is writable.
    if unsafe { LookupPrivilegeValueW(std::ptr::null(), wide_name.as_ptr(), &mut luid) } == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        return Err(super::privilege_window::thread_last_error());
    }

    let removal = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_REMOVED,
        }],
    };
    // SAFETY: `token.0` is an open thread token with `TOKEN_QUERY |
    // TOKEN_ADJUST_PRIVILEGES`, and `removal` is a valid single-entry
    // `TOKEN_PRIVILEGES`.
    let ok = unsafe {
        AdjustTokenPrivileges(
            token.0,
            0,
            &removal,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `GetLastError` reads the calling thread's last-error slot.
    // `ERROR_NOT_ALL_ASSIGNED` means the privilege was not in the token, which
    // is the denial this helper wants.
    let last_err = super::privilege_window::thread_last_error();
    if ok == 0 {
        return Err(last_err);
    }
    Ok(())
}

fn aligned_words(byte_len: u32) -> Vec<usize> {
    vec![0; (byte_len as usize).div_ceil(std::mem::size_of::<usize>())]
}

fn token_information(
    token: HANDLE,
    class: windows_sys::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> Option<Vec<usize>> {
    let mut required = 0u32;
    // SAFETY: The null/zero call is the documented size query. `token` stays
    // alive in the caller's `OwnedHandle` for both calls.
    unsafe {
        GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut required);
    }
    if required == 0 {
        return None;
    }

    let mut buffer = aligned_words(required);
    // SAFETY: The machine-word buffer is suitably aligned and has at least
    // `required` writable bytes. The API initializes those bytes on success.
    let ok = unsafe {
        GetTokenInformation(
            token,
            class,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    };
    (ok != 0).then_some(buffer)
}

fn principal_name(sid: PSID) -> Option<String> {
    let mut name_len = 0u32;
    let mut domain_len = 0u32;
    let mut use_kind: SID_NAME_USE = 0;
    // SAFETY: This is the documented size query for a SID validated by the
    // caller. No output buffers are supplied in this first call.
    unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            std::ptr::null_mut(),
            &mut name_len,
            std::ptr::null_mut(),
            &mut domain_len,
            &mut use_kind,
        );
    }
    if name_len == 0 {
        return None;
    }

    let mut name = vec![0u16; name_len as usize];
    let mut domain = vec![0u16; domain_len as usize];
    let domain_ptr = if domain.is_empty() {
        std::ptr::null_mut()
    } else {
        domain.as_mut_ptr()
    };
    // SAFETY: Both UTF-16 buffers have the capacities reported by the size
    // query, and `sid` remains owned by the surrounding token/descriptor.
    let ok = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain_ptr,
            &mut domain_len,
            &mut use_kind,
        )
    };
    if ok == 0 {
        return None;
    }

    let name = &name[..usize::min(name_len as usize, name.len())];
    Some(String::from_utf16_lossy(
        name.strip_suffix(&[0]).unwrap_or(name),
    ))
}

fn principal(sid: PSID) -> Option<Principal> {
    // SAFETY: IsValidSid accepts an opaque SID pointer and performs the shape
    // validation needed before the sub-authority accessors below.
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return None;
    }
    // SAFETY: `sid` was validated above; these accessors return pointers into
    // the still-live SID allocation.
    let count = unsafe { GetSidSubAuthorityCount(sid).as_ref().copied() }?;
    if count == 0 {
        return None;
    }
    // SAFETY: `count - 1` is in range for this validated SID.
    let rid = unsafe { GetSidSubAuthority(sid, u32::from(count - 1)).as_ref() }.copied()?;
    Some(Principal {
        id: i64::from(rid),
        name: principal_name(sid),
    })
}

/// Return the current process token's user and primary-group principals.
pub fn current_process_ownership() -> Option<Ownership> {
    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: `raw_token` is a valid out-pointer. A successful handle is
    // immediately transferred to the RAII owner below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return None;
    }
    let token = OwnedHandle(raw_token);

    let user_buffer = token_information(token.0, TokenUser)?;
    if user_buffer.len() * std::mem::size_of::<usize>() < std::mem::size_of::<TOKEN_USER>() {
        return None;
    }
    // SAFETY: token_information returns a word-aligned buffer initialized as
    // TOKEN_USER for this information class.
    let token_user = unsafe { &*(user_buffer.as_ptr().cast::<TOKEN_USER>()) };
    let user = principal(token_user.User.Sid)?;

    let group_buffer = token_information(token.0, TokenPrimaryGroup)?;
    if group_buffer.len() * std::mem::size_of::<usize>()
        < std::mem::size_of::<TOKEN_PRIMARY_GROUP>()
    {
        return None;
    }
    // SAFETY: As above, with the TokenPrimaryGroup information class.
    let token_group = unsafe { &*(group_buffer.as_ptr().cast::<TOKEN_PRIMARY_GROUP>()) };
    let group = principal(token_group.PrimaryGroup)?;

    Some(Ownership { user, group })
}

/// Return the owner and primary-group principals from a file security
/// descriptor. Failure is intentionally optional: GNU falls back to the
/// current process identity when accurate security information is unavailable.
pub fn file_ownership(path: &Path) -> Option<Ownership> {
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let requested = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
    let mut required = 0u32;
    // SAFETY: This is the documented size query; no descriptor buffer is
    // supplied, and `wide_path` is NUL-terminated.
    unsafe {
        GetFileSecurityW(
            wide_path.as_ptr(),
            requested,
            std::ptr::null_mut(),
            0,
            &mut required,
        );
    }
    if required == 0 {
        return None;
    }

    let mut descriptor = aligned_words(required);
    // SAFETY: The aligned buffer contains at least `required` writable bytes
    // and lives until both returned SID pointers have been converted.
    if unsafe {
        GetFileSecurityW(
            wide_path.as_ptr(),
            requested,
            descriptor.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return None;
    }

    let descriptor_ptr = descriptor.as_mut_ptr().cast();
    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut group_sid: PSID = std::ptr::null_mut();
    let mut defaulted = 0;
    // SAFETY: `descriptor_ptr` points to a successfully initialized security
    // descriptor and all out-pointers are valid for the duration of the calls.
    if unsafe { GetSecurityDescriptorOwner(descriptor_ptr, &mut owner_sid, &mut defaulted) } == 0
        || unsafe { GetSecurityDescriptorGroup(descriptor_ptr, &mut group_sid, &mut defaulted) }
            == 0
    {
        return None;
    }

    Some(Ownership {
        user: principal(owner_sid)?,
        group: principal(group_sid)?,
    })
}
