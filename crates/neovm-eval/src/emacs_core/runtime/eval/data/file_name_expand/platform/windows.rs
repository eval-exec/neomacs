use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::system_vocab::file_names::{
    dostounix_filename_bytes, dostounix_filename_str, file_name_absolute_bytes_p,
    host_path_to_lisp_file_name_string,
};

/// Backslash-normalized string inputs for Windows `expand-file-name`, tracking
/// GNU's fast-path preservation rule (`src/fileio.c:1345-1361, 1727, 1738`).
pub(in super::super) struct NormalizedStrInputs {
    had_backslash: bool,
    expanded_tilde: bool,
    name: String,
    default_dir: Option<String>,
    home_override: Option<String>,
}

impl NormalizedStrInputs {
    pub(in super::super) fn new(
        name: &str,
        default_dir: Option<&str>,
        home_override: Option<&str>,
    ) -> Self {
        let had_backslash = name.contains('\\');
        let name = name.replace('\\', "/");
        let expanded_tilde = name == "~" || name.starts_with("~/");
        Self {
            had_backslash,
            expanded_tilde,
            name,
            default_dir: default_dir.map(|dir| dir.replace('\\', "/")),
            home_override: home_override.map(|home| home.replace('\\', "/")),
        }
    }

    #[inline]
    pub(in super::super) fn name(&self) -> &str {
        self.name.as_str()
    }

    #[inline]
    pub(in super::super) fn default_dir(&self) -> Option<&str> {
        self.default_dir.as_deref()
    }

    #[inline]
    pub(in super::super) fn home_override(&self) -> Option<&str> {
        self.home_override.as_deref()
    }

    #[inline]
    pub(in super::super) fn normalize_expanded(&self, expanded: String) -> String {
        expanded.replace('\\', "/")
    }

    #[inline]
    pub(in super::super) fn finalize_absolute(&self, expanded: &str, cleaned: String) -> String {
        // GNU Fexpand_file_name (src/fileio.c:1345-1361, 1727, 1738):
        // clean forward-slash absolute names (e.g. "C:/foo") return via the
        // fast path unchanged; any backslash normalization, tilde expansion,
        // or dot/slash canonicalization lowercases the drive letter via
        // DRIVE_LETTER(drive) + dostounix_filename.
        if self.had_backslash || self.expanded_tilde || cleaned != expanded {
            dostounix_filename_str(&cleaned)
        } else {
            cleaned
        }
    }

    #[inline]
    pub(in super::super) fn finalize_joined(&self, cleaned: String) -> String {
        dostounix_filename_str(&cleaned)
    }
}

/// Backslash-normalized byte inputs for Windows `expand-file-name`.
pub(in super::super) struct NormalizedByteInputs {
    had_backslash: bool,
    expanded_tilde: bool,
    name: Vec<u8>,
    default_dir: Option<Vec<u8>>,
    home_override: Option<Vec<u8>>,
}

fn replace_backslashes_bytes(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect()
}

impl NormalizedByteInputs {
    pub(in super::super) fn new(
        name: &[u8],
        default_dir: Option<&[u8]>,
        home_override: Option<&[u8]>,
    ) -> Self {
        let had_backslash = name.contains(&b'\\');
        let name = replace_backslashes_bytes(name);
        let expanded_tilde = name == b"~" || name.starts_with(b"~/");
        Self {
            had_backslash,
            expanded_tilde,
            name,
            default_dir: default_dir.map(replace_backslashes_bytes),
            home_override: home_override.map(replace_backslashes_bytes),
        }
    }

    #[inline]
    pub(in super::super) fn name(&self) -> &[u8] {
        self.name.as_slice()
    }

    #[inline]
    pub(in super::super) fn default_dir(&self) -> Option<&[u8]> {
        self.default_dir.as_deref()
    }

    #[inline]
    pub(in super::super) fn home_override(&self) -> Option<&[u8]> {
        self.home_override.as_deref()
    }

    #[inline]
    pub(in super::super) fn normalize_expanded(&self, mut expanded: Vec<u8>) -> Vec<u8> {
        for byte in &mut expanded {
            if *byte == b'\\' {
                *byte = b'/';
            }
        }
        expanded
    }

    #[inline]
    pub(in super::super) fn finalize_absolute(&self, expanded: &[u8], cleaned: &mut Vec<u8>) {
        if self.had_backslash || self.expanded_tilde || cleaned.as_slice() != expanded {
            dostounix_filename_bytes(cleaned);
        }
    }

    #[inline]
    pub(in super::super) fn finalize_joined(&self, cleaned: &mut Vec<u8>) {
        dostounix_filename_bytes(cleaned);
    }
}

#[inline]
pub(in super::super) fn env_home_key_matches(key: &[u8]) -> bool {
    key.eq_ignore_ascii_case(b"HOME")
}

#[inline]
pub(in super::super) fn default_home_when_unset_in_process_env() -> Option<Vec<u8>> {
    home_env_bytes()
}

pub(in super::super) fn home_env_bytes() -> Option<Vec<u8>> {
    let home = neovm_value::system_vocab::w32_env::resolve_windows_home();
    Some(ForeignBytes::from_os_str(&home.path).into_bytes())
}

#[inline]
pub(in super::super) fn user_homedir_bytes(_user: &[u8]) -> Option<Vec<u8>> {
    None
}

#[inline]
pub(in super::super) fn user_homedir(_user: &str) -> Option<String> {
    None
}

pub(in super::super) fn current_user_home_bytes() -> Option<Vec<u8>> {
    // GNU `w32.c init_user_info` (`src/w32.c:2360-2384`) initializes
    // `dflt_passwd.pw_dir` from the `init_environment`-resolved `HOME`, so
    // `getpwuid(getuid())->pw_dir` yields the same HOME even when Lisp removes
    // or negatively shadows `HOME` in `process-environment`.
    home_env_bytes()
}

pub(in super::super) fn current_dir_string() -> String {
    std::env::current_dir()
        .map(|dir| host_path_to_lisp_file_name_string(&dir))
        .unwrap_or_else(|_| "/".to_string())
}

pub(in super::super) fn current_dir_bytes() -> Vec<u8> {
    match std::env::current_dir() {
        Ok(dir) => ForeignBytes::from_host_path(&dir).into_bytes(),
        Err(_) => b"/".to_vec(),
    }
}

#[inline]
pub(in super::super) fn lisp_file_name_absolute_system_p(bytes: &[u8]) -> bool {
    // A tilde-prefixed name is "absolute" per `file-name-absolute-p` but still
    // needs ~-expansion (cf. GNU `file_name_absolute_no_tilde_p`). Exclude tilde,
    // matching the Unix branch (which only treats a leading `/` as system-absolute).
    bytes.first() != Some(&b'~') && file_name_absolute_bytes_p(bytes)
}
