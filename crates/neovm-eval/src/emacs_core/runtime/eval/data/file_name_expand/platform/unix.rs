use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;

/// Zero-allocation borrowed inputs for Unix `expand-file-name`.
pub(in super::super) struct NormalizedStrInputs<'a> {
    name: &'a str,
    default_dir: Option<&'a str>,
    home_override: Option<&'a str>,
}

impl<'a> NormalizedStrInputs<'a> {
    #[inline]
    pub(in super::super) fn new(
        name: &'a str,
        default_dir: Option<&'a str>,
        home_override: Option<&'a str>,
    ) -> Self {
        Self {
            name,
            default_dir,
            home_override,
        }
    }

    #[inline]
    pub(in super::super) fn name(&self) -> &str {
        self.name
    }

    #[inline]
    pub(in super::super) fn default_dir(&self) -> Option<&str> {
        self.default_dir
    }

    #[inline]
    pub(in super::super) fn home_override(&self) -> Option<&str> {
        self.home_override
    }

    #[inline]
    pub(in super::super) fn normalize_expanded(&self, expanded: String) -> String {
        expanded
    }

    #[inline]
    pub(in super::super) fn finalize_absolute(&self, _expanded: &str, cleaned: String) -> String {
        cleaned
    }

    #[inline]
    pub(in super::super) fn finalize_joined(&self, cleaned: String) -> String {
        cleaned
    }
}

/// Zero-allocation borrowed byte inputs for Unix `expand-file-name`.
pub(in super::super) struct NormalizedByteInputs<'a> {
    name: &'a [u8],
    default_dir: Option<&'a [u8]>,
    home_override: Option<&'a [u8]>,
}

impl<'a> NormalizedByteInputs<'a> {
    #[inline]
    pub(in super::super) fn new(
        name: &'a [u8],
        default_dir: Option<&'a [u8]>,
        home_override: Option<&'a [u8]>,
    ) -> Self {
        Self {
            name,
            default_dir,
            home_override,
        }
    }

    #[inline]
    pub(in super::super) fn name(&self) -> &[u8] {
        self.name
    }

    #[inline]
    pub(in super::super) fn default_dir(&self) -> Option<&[u8]> {
        self.default_dir
    }

    #[inline]
    pub(in super::super) fn home_override(&self) -> Option<&[u8]> {
        self.home_override
    }

    #[inline]
    pub(in super::super) fn normalize_expanded(&self, expanded: Vec<u8>) -> Vec<u8> {
        expanded
    }

    #[inline]
    pub(in super::super) fn finalize_absolute(&self, _expanded: &[u8], _cleaned: &mut Vec<u8>) {}

    #[inline]
    pub(in super::super) fn finalize_joined(&self, _cleaned: &mut Vec<u8>) {}
}

#[inline]
pub(in super::super) fn env_home_key_matches(key: &[u8]) -> bool {
    key == b"HOME"
}

#[inline]
pub(in super::super) fn default_home_when_unset_in_process_env() -> Option<Vec<u8>> {
    current_user_home_bytes()
}

pub(in super::super) fn home_env_bytes() -> Option<Vec<u8>> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.as_bytes().to_vec());
    }
    current_user_home_bytes()
}

pub(in super::super) fn user_homedir_bytes(user: &[u8]) -> Option<Vec<u8>> {
    let user = CString::new(user).ok()?;
    let passwd = unsafe { libc::getpwnam(user.as_ptr()) };
    if passwd.is_null() {
        return None;
    }
    let pw_dir = unsafe { (*passwd).pw_dir };
    if pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pw_dir) }.to_bytes();
    if !dir.starts_with(b"/") {
        return None;
    }
    Some(dir.to_vec())
}

pub(in super::super) fn user_homedir(user: &str) -> Option<String> {
    let user = CString::new(user).ok()?;
    let passwd = unsafe { libc::getpwnam(user.as_ptr()) };
    if passwd.is_null() {
        return None;
    }
    let pw_dir = unsafe { (*passwd).pw_dir };
    if pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pw_dir) };
    if !dir.to_bytes().starts_with(b"/") {
        return None;
    }
    Some(dir.to_string_lossy().into_owned())
}

pub(in super::super) fn current_user_home_bytes() -> Option<Vec<u8>> {
    for var in ["LOGNAME", "USER"] {
        if let Some(user) = std::env::var_os(var)
            && let Some(home) = user_homedir_bytes(user.as_bytes())
        {
            return Some(home);
        }
    }
    let passwd = unsafe { libc::getpwuid(libc::getuid()) };
    if passwd.is_null() {
        return None;
    }
    let pw_dir = unsafe { (*passwd).pw_dir };
    if pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pw_dir) }.to_bytes();
    if dir.is_empty() {
        return None;
    }
    Some(dir.to_vec())
}

pub(in super::super) fn current_dir_string() -> String {
    std::env::current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_string())
}

pub(in super::super) fn current_dir_bytes() -> Vec<u8> {
    match std::env::current_dir() {
        Ok(dir) => dir.as_os_str().as_bytes().to_vec(),
        Err(_) => b"/".to_vec(),
    }
}

#[inline]
pub(in super::super) fn lisp_file_name_absolute_system_p(bytes: &[u8]) -> bool {
    bytes.first() == Some(&b'/')
}
