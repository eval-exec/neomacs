//! Runtime-owned host and user identity.
//!
//! Portable dumps preserve Lisp state from the build process, but identity
//! values describe the process that loaded the image.  This module is the one
//! lifecycle seam that captures those values, installs their Lisp variables,
//! and tracks GNU's owned-versus-overridden `system-name` distinction.

use super::eval::Context;
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::value::{Value, eq_value};

/// Which kernel credential a Lisp identity primitive requests.
///
/// Keeping effective and real credentials exhaustive prevents the six Lisp
/// entry points from encoding that distinction as duplicated platform calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CredentialScope {
    Effective,
    Real,
}

/// A process user ID, kept distinct from a group ID at the host boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct UserId(i64);

impl From<UserId> for i64 {
    fn from(id: UserId) -> Self {
        id.0
    }
}

/// A process group ID, kept distinct from a user ID at the host boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct GroupId(i64);

impl From<GroupId> for i64 {
    fn from(id: GroupId) -> Self {
        id.0
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PasswdEntry {
    pub(crate) login: ForeignBytes,
    pub(crate) gecos: ForeignBytes,
}

std::cfg_select! {
    unix => {
        use std::ffi::{CStr, CString};

        const SECONDARY_LOGIN_ENV: &str = "USER";

        fn passwd_entry_from_raw(passwd: &libc::passwd) -> Option<PasswdEntry> {
            if passwd.pw_name.is_null() {
                return None;
            }
            let login = ForeignBytes::from_c_str(unsafe { CStr::from_ptr(passwd.pw_name) });
            let gecos = if passwd.pw_gecos.is_null() {
                ForeignBytes::default()
            } else {
                ForeignBytes::from_c_str(unsafe { CStr::from_ptr(passwd.pw_gecos) })
            };
            Some(PasswdEntry { login, gecos })
        }

        // Miri implements neither `getpwuid_r` nor `getpwnam_r`; a failed
        // lookup is already a supported outcome (the caller falls back to the
        // environment), so interpreted runs take it instead of aborting.
        #[cfg(miri)]
        fn lookup_passwd_by_uid(_uid: i64) -> Option<PasswdEntry> {
            None
        }

        #[cfg(not(miri))]
        fn lookup_passwd_by_uid(uid: i64) -> Option<PasswdEntry> {
            let uid = libc::uid_t::try_from(uid).ok()?;
            // SAFETY: `libc::passwd` is a C POD struct; `getpwuid_r` populates
            // `entry` and writes string storage into `buf` when it returns `0`
            // with a non-null `result`.
            unsafe {
                neovm_value::system_vocab::posix_lookup::retry_erange_lookup::<
                    libc::passwd,
                    PasswdEntry,
                >(
                    |entry, buf, len, result| libc::getpwuid_r(uid, entry, buf, len, result),
                    passwd_entry_from_raw,
                )
            }
        }

        #[cfg(miri)]
        fn lookup_passwd_by_login(_login: &ForeignBytes) -> Option<PasswdEntry> {
            None
        }

        #[cfg(not(miri))]
        fn lookup_passwd_by_login(login: &ForeignBytes) -> Option<PasswdEntry> {
            let login = CString::new(login.as_bytes()).ok()?;
            // SAFETY: `libc::passwd` is a C POD struct; `login` is a valid
            // NUL-terminated C string; `getpwnam_r` populates `entry` and
            // writes string storage into `buf` when it returns `0` with a
            // non-null `result`.
            unsafe {
                neovm_value::system_vocab::posix_lookup::retry_erange_lookup::<
                    libc::passwd,
                    PasswdEntry,
                >(
                    |entry, buf, len, result| {
                        libc::getpwnam_r(login.as_ptr(), entry, buf, len, result)
                    },
                    passwd_entry_from_raw,
                )
            }
        }

        pub(crate) fn effective_uid() -> i64 {
            unsafe { libc::geteuid() as i64 }
        }

        fn real_uid() -> i64 {
            unsafe { libc::getuid() as i64 }
        }

        fn effective_gid() -> i64 {
            unsafe { libc::getegid() as i64 }
        }

        fn real_gid() -> i64 {
            unsafe { libc::getgid() as i64 }
        }

        fn capture_platform_identity() -> PlatformIdentity {
            let environment_login = login_name_from_env();
            PlatformIdentity {
                effective_passwd: lookup_passwd_by_uid(effective_uid()),
                environment_passwd: environment_login
                    .as_ref()
                    .and_then(lookup_passwd_by_login),
                environment_login,
                real_passwd: lookup_passwd_by_uid(real_uid()),
            }
        }
    }
    windows => {
        const SECONDARY_LOGIN_ENV: &str = "USERNAME";

        fn eq_ignore_case(left: &ForeignBytes, right: &ForeignBytes) -> bool {
            left.as_bytes().eq_ignore_ascii_case(right.as_bytes())
        }

        fn windows_account() -> (PasswdEntry, i64, i64) {
            let (login, uid, gid) = neovm_value::system_vocab::w32_security::current_process_ownership()
                .map(|identity| {
                    (
                        identity.user.name.unwrap_or_else(|| "unknown".to_string()),
                        identity.user.id,
                        identity.group.id,
                    )
                })
                .unwrap_or_else(|| {
                // This is GNU w32.c's fallback after token/SID lookup fails.
                let login = whoami::username().unwrap_or_else(|_| "unknown".to_string());
                let uid = if login.eq_ignore_ascii_case("administrator") {
                    0
                } else {
                    123
                };
                    (login, uid, uid)
                });
            // GNU w32.c leaves its synthetic passwd `pw_gecos` empty.
            (
                PasswdEntry {
                    login: login.into(),
                    gecos: ForeignBytes::default(),
                },
                uid,
                gid,
            )
        }

        fn lookup_passwd_by_uid(uid: i64) -> Option<PasswdEntry> {
            let (entry, effective_uid, _) = windows_account();
            (uid == effective_uid).then_some(entry)
        }

        fn lookup_passwd_by_login(login: &ForeignBytes) -> Option<PasswdEntry> {
            let (mut entry, _, _) = windows_account();
            let environment_alias = login_name_from_env();
            if !eq_ignore_case(&entry.login, login)
                && environment_alias
                    .as_ref()
                    .is_none_or(|alias| !eq_ignore_case(alias, login))
            {
                return None;
            }
            entry.login = login.clone();
            Some(entry)
        }

        pub(crate) fn effective_uid() -> i64 {
            windows_account().1
        }

        fn real_uid() -> i64 {
            effective_uid()
        }

        fn effective_gid() -> i64 {
            windows_account().2
        }

        fn real_gid() -> i64 {
            effective_gid()
        }

        fn capture_platform_identity() -> PlatformIdentity {
            let environment_login = login_name_from_env();
            let (native_passwd, _, _) = windows_account();
            let environment_passwd = environment_login.as_ref().map(|login| {
                let mut entry = native_passwd.clone();
                entry.login = login.clone();
                entry
            });
            PlatformIdentity {
                effective_passwd: Some(native_passwd.clone()),
                environment_login,
                environment_passwd,
                real_passwd: Some(native_passwd),
            }
        }
    }
    _ => {
        const SECONDARY_LOGIN_ENV: &str = "USER";

        fn lookup_passwd_by_uid(_uid: i64) -> Option<PasswdEntry> {
            None
        }

        fn lookup_passwd_by_login(_login: &ForeignBytes) -> Option<PasswdEntry> {
            None
        }

        pub(crate) fn effective_uid() -> i64 {
            0
        }

        fn real_uid() -> i64 {
            effective_uid()
        }

        fn effective_gid() -> i64 {
            0
        }

        fn real_gid() -> i64 {
            effective_gid()
        }

        fn capture_platform_identity() -> PlatformIdentity {
            let environment_login = login_name_from_env();
            PlatformIdentity {
                effective_passwd: lookup_passwd_by_uid(effective_uid()),
                environment_passwd: environment_login
                    .as_ref()
                    .and_then(lookup_passwd_by_login),
                environment_login,
                real_passwd: lookup_passwd_by_uid(real_uid()),
            }
        }
    }
}

/// Read the process user credential directly from the platform identity seam.
#[doc(hidden)]
pub fn process_user_id(scope: CredentialScope) -> UserId {
    UserId(match scope {
        CredentialScope::Effective => effective_uid(),
        CredentialScope::Real => real_uid(),
    })
}

/// Read the process group credential directly from the platform identity seam.
#[doc(hidden)]
pub fn process_group_id(scope: CredentialScope) -> GroupId {
    GroupId(match scope {
        CredentialScope::Effective => effective_gid(),
        CredentialScope::Real => real_gid(),
    })
}

fn login_name_from_env() -> Option<ForeignBytes> {
    std::env::var_os("LOGNAME")
        .or_else(|| std::env::var_os(SECONDARY_LOGIN_ENV))
        .map(|name| ForeignBytes::from_os_str(&name))
}

pub(crate) fn lookup_login_by_uid(uid: i64) -> Option<ForeignBytes> {
    lookup_passwd_by_uid(uid).map(|entry| entry.login)
}

pub(crate) fn canonical_full_name(entry: &PasswdEntry) -> ForeignBytes {
    let gecos = entry.gecos.as_bytes();
    let end = memchr::memchr(b',', gecos).unwrap_or(gecos.len());
    ForeignBytes::from(gecos[..end].to_vec())
}

pub(crate) fn lookup_full_name_by_uid(uid: i64) -> Option<ForeignBytes> {
    lookup_passwd_by_uid(uid).map(|entry| canonical_full_name(&entry))
}

pub(crate) fn lookup_full_name_by_login(login: &ForeignBytes) -> Option<ForeignBytes> {
    lookup_passwd_by_login(login).map(|entry| canonical_full_name(&entry))
}

fn normalized_system_name() -> ForeignBytes {
    // `hostname::get` asks `sysconf(_SC_HOST_NAME_MAX)`, which Miri does not
    // implement; take the crate's own failure fallback instead of aborting.
    #[cfg(miri)]
    let name = ForeignBytes::from("localhost");
    #[cfg(not(miri))]
    let name = hostname::get().map_or_else(
        |_| ForeignBytes::from("localhost"),
        |name| ForeignBytes::from_os_str(&name),
    );
    let mut bytes = name.into_bytes();
    for byte in &mut bytes {
        if matches!(byte, b' ' | b'\t') {
            *byte = b'-';
        }
    }
    ForeignBytes::from(bytes)
}

pub(crate) fn operating_system_release_value() -> Value {
    sysinfo::System::kernel_version()
        .map(Value::string)
        .unwrap_or(Value::NIL)
}

struct PlatformIdentity {
    effective_passwd: Option<PasswdEntry>,
    environment_login: Option<ForeignBytes>,
    environment_passwd: Option<PasswdEntry>,
    real_passwd: Option<PasswdEntry>,
}

impl PlatformIdentity {
    #[doc(hidden)]
    pub fn capture() -> Self {
        capture_platform_identity()
    }

    #[doc(hidden)]
    pub fn login_name(&self) -> ForeignBytes {
        self.environment_login
            .clone()
            .or_else(|| {
                self.effective_passwd
                    .as_ref()
                    .map(|entry| entry.login.clone())
            })
            .unwrap_or_else(|| ForeignBytes::from("unknown"))
    }

    #[doc(hidden)]
    pub fn real_login_name(&self) -> ForeignBytes {
        self.real_passwd
            .as_ref()
            .map(|entry| entry.login.clone())
            .unwrap_or_else(|| ForeignBytes::from("unknown"))
    }

    #[doc(hidden)]
    pub fn full_name(&self) -> ForeignBytes {
        if let Some(name) = std::env::var_os("NAME") {
            return ForeignBytes::from_os_str(&name);
        }

        let login = self.login_name();
        let entry = if login == self.real_login_name() {
            self.environment_passwd
                .as_ref()
                .or_else(|| {
                    self.effective_passwd
                        .as_ref()
                        .filter(|entry| entry.login == login)
                })
                .or_else(|| {
                    self.real_passwd
                        .as_ref()
                        .filter(|entry| entry.login == login)
                })
        } else {
            self.effective_passwd.as_ref()
        };
        entry
            .map(canonical_full_name)
            .unwrap_or_else(|| ForeignBytes::from("unknown"))
    }
}

pub(crate) struct RuntimeIdentity {
    operating_system_release: Value,
    system_name: ForeignBytes,
    user_full_name: Value,
    user_login_name: Value,
    user_real_login_name: Value,
}

impl RuntimeIdentity {
    #[doc(hidden)]
    pub fn capture() -> Self {
        let platform = PlatformIdentity::capture();
        Self {
            operating_system_release: operating_system_release_value(),
            system_name: normalized_system_name(),
            user_full_name: platform.full_name().into_value_by_content(),
            user_login_name: platform.login_name().into_value_by_content(),
            user_real_login_name: platform.real_login_name().into_value_by_content(),
        }
    }

    #[doc(hidden)]
    pub fn install(self, eval: &mut Context) {
        install_system_name(eval, self.system_name);
        for (name, value) in [
            ("operating-system-release", self.operating_system_release),
            ("user-full-name", self.user_full_name),
            ("user-login-name", self.user_login_name),
            ("user-real-login-name", self.user_real_login_name),
        ] {
            eval.set_variable(name, value);
            eval.obarray_mut().make_special(name);
        }
    }
}

fn install_system_name(eval: &mut Context, name: ForeignBytes) {
    // GNU sysdep.c:init_system_name retains Vsystem_name when its bytes still
    // equal the current hostname.  This preserves object identity across
    // unchanged refreshes; only the refresh permission check below uses `eq`.
    // Read as the running owner's variable: a refresh also runs after a
    // World admitted threads, when a raw canonical read answers nothing.
    let value = eval
        .builtin_var_value_by_name("system-name")
        .filter(|value| {
            value
                .as_lisp_string()
                .is_some_and(|current| current.as_bytes() == name.as_bytes())
        })
        .unwrap_or_else(|| name.into_value_by_content());
    eval.set_variable("system-name", value);
    eval.obarray_mut().make_special("system-name");
    *eval.cached_system_name = value;
}

fn refresh_system_name_from(eval: &mut Context, name: ForeignBytes) {
    let visible = eval
        .builtin_var_value_by_name("system-name")
        .unwrap_or(Value::NIL);
    if eq_value(&visible, &eval.cached_system_name) {
        install_system_name(eval, name);
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn refresh_system_name(eval: &mut Context) {
    refresh_system_name_from(eval, normalized_system_name());
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn install(eval: &mut Context) {
    RuntimeIdentity::capture().install(eval);
}

#[cfg(test)]
#[path = "tests/runtime_identity_test.rs"]
mod tests;
