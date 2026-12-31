//! Pure Lisp file-name <-> host path conversions and `substitute-in-file-name`
//! (stage-4 W1/E3: moved from `neovm-core`'s system `fileio` module).
//!
//! GNU keeps file names as Lisp strings until the system-call boundary; these
//! helpers only spell paths into Lisp syntax (and substitute environment
//! variables), so no evaluator, display or host authority is involved.  Code
//! that runs Lisp (expansion against the default directory, file-name handler
//! dispatch, locking) stays in the system layer.

use std::borrow::Cow;
#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(windows)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::heap_types::LispString;

/// GNU `normalize_filename(fp, sep)` (`src/w32.c:2496-2533`): lower-case a
/// leading ASCII drive letter `A:`..`Z:` and convert directory separators
/// (`/` or `\`) to `sep`.
///
/// Safe on Emacs multibyte/UTF-8 bytes because ASCII bytes `0x00..=0x7F` never
/// appear as continuation bytes of any multibyte sequence.
fn normalize_filename_bytes(bytes: &mut [u8], sep: u8) {
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_uppercase() {
        bytes[0] = bytes[0].to_ascii_lowercase();
    }
    let other = if sep == b'/' { b'\\' } else { b'/' };
    for byte in bytes {
        if *byte == other {
            *byte = sep;
        }
    }
}

/// GNU `dostounix_filename` -> `normalize_filename(fp, '/')`
/// (`src/w32.c:2496-2526`): lower-case a leading ASCII drive letter `A:`..`Z:`
/// and convert every `\` directory separator to `/`.
pub fn dostounix_filename_bytes(bytes: &mut [u8]) {
    normalize_filename_bytes(bytes, b'/');
}

/// GNU `unixtodos_filename` -> `normalize_filename(fp, '\\')`
/// (`src/w32.c:2496-2533`): lower-case a leading ASCII drive letter `A:`..`Z:`
/// and convert every `/` directory separator to `\`.
///
/// Crate-visible byte twin of [`unixtodos_filename_units`]. Production spawn
/// uses the UTF-16 form. This stays for a future `map_w32_filename` byte path.
#[cfg(test)]
pub(crate) fn unixtodos_filename_bytes(bytes: &mut [u8]) {
    normalize_filename_bytes(bytes, b'\\');
}

/// UTF-16 twin of [`unixtodos_filename_bytes`] (`src/w32.c:2496-2533`).
///
/// Operates directly on UTF-16 code units so WTF-8 unpaired surrogates pass
/// through losslessly without `to_string_lossy()`. Does NOT strip `\\?\`
/// verbatim prefixes (GNU `sys_spawnve` passes them through with separators
/// converted).
pub fn unixtodos_filename_units(units: &mut [u16]) {
    if units.len() >= 2
        && units[1] == b':' as u16
        && (b'A' as u16..=b'Z' as u16).contains(&units[0])
    {
        units[0] += b'a' as u16 - b'A' as u16;
    }
    for unit in units {
        if *unit == b'/' as u16 {
            *unit = b'\\' as u16;
        }
    }
}

/// GNU `create_child` working-directory separator loop (`src/w32proc.c:2134-2141`):
/// convert `/` to `\` in UTF-16 code units without altering drive letter case
/// or stripping verbatim prefixes.
pub fn swap_unix_slashes_to_dos_units(units: &mut [u16]) {
    for unit in units {
        if *unit == b'/' as u16 {
            *unit = b'\\' as u16;
        }
    }
}

/// Lossless Windows `OsStr` wrapper around [`unixtodos_filename_units`] for
/// GNU `sys_spawnve` (`src/w32proc.c:2746-2756`).
#[cfg(windows)]
pub fn unixtodos_filename_os(os: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let mut units: Vec<u16> = os.encode_wide().collect();
    unixtodos_filename_units(&mut units);
    OsString::from_wide(&units)
}

/// Lossless Windows `OsStr` wrapper around [`swap_unix_slashes_to_dos_units`]
/// for GNU `create_child` `dir` (`src/w32proc.c:2134-2141`).
#[cfg(windows)]
pub fn swap_unix_slashes_to_dos_os(os: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let mut units: Vec<u16> = os.encode_wide().collect();
    swap_unix_slashes_to_dos_units(&mut units);
    OsString::from_wide(&units)
}

/// Lossless Windows `OsStr` twin of [`dostounix_filename_bytes`].
#[cfg(windows)]
pub fn dostounix_filename_os(os: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let mut units: Vec<u16> = os.encode_wide().collect();
    if let [drive, colon, ..] = units.as_mut_slice()
        && *colon == u16::from(b':')
        && (u16::from(b'A')..=u16::from(b'Z')).contains(drive)
    {
        *drive += u16::from(b'a' - b'A');
    }
    for unit in &mut units {
        if *unit == u16::from(b'\\') {
            *unit = u16::from(b'/');
        }
    }
    OsString::from_wide(&units)
}

/// String twin of [`dostounix_filename_bytes`].
pub fn dostounix_filename_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii_uppercase() && chars.as_str().starts_with(':') {
            out.push(first.to_ascii_lowercase());
        } else if first == '\\' {
            out.push('/');
        } else {
            out.push(first);
        }
        for ch in chars {
            out.push(if ch == '\\' { '/' } else { ch });
        }
    }
    out
}

/// GNU `init_environment` `emacs_dir` spelling (`src/w32.c:3048-3059`):
/// convert `\` to `/` while preserving the drive letter case (used when
/// synthesizing the default `SHELL` / `shell-file-name` `cmdproxy.exe` path
/// from `path_exec`, unlike `dostounix_filename` which lower-cases the drive).
pub fn windows_emacs_dir_slashes_str(input: &str) -> String {
    input.replace('\\', "/")
}

/// Strip a Windows verbatim path prefix (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share...` -> `\\server\share...`, plus the slash-converted
/// `//?/` equivalents) before presenting a host path to Lisp.
///
/// `std::fs::canonicalize` on Windows returns verbatim Win32 paths such as
/// `\\?\C:\Users\...\etc`; GNU Emacs never exposes verbatim prefixes to Lisp
/// (`//?/C:/...` breaks `locate-file`, `load-theme`, etc.).
pub fn strip_windows_verbatim_prefix_str(raw: &str) -> Cow<'_, str> {
    if let Some(rest) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix("//?/UNC/"))
    {
        return Cow::Owned(format!("//{rest}"));
    }
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Cow::Borrowed(rest);
        }
    }
    Cow::Borrowed(raw)
}

#[cfg(any(windows, test))]
fn windows_host_path_str_to_lisp_file_name(raw: &str) -> String {
    let stripped = strip_windows_verbatim_prefix_str(raw);
    dostounix_filename_str(&stripped)
}

#[cfg(windows)]
fn host_path_to_lisp_file_name_string_inner(path: &Path) -> String {
    windows_host_path_str_to_lisp_file_name(&path.to_string_lossy())
}

#[cfg(not(windows))]
fn host_path_to_lisp_file_name_string_inner(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Convert a host path spelling into GNU's Lisp-visible file-name syntax.
///
/// GNU's Windows port presents file names to Lisp with `/` directory
/// separators, and converts to DOS separators only at the system-call layer
/// (`dostounix_filename`, `unixtodos_filename`, `map_w32_filename`).  Keep the
/// same boundary in Rust code that seeds Lisp variables from host paths.
pub fn host_path_to_lisp_file_name_string(path: &Path) -> String {
    host_path_to_lisp_file_name_string_inner(path)
}

/// Convert an OS path back to a Lisp file-name string at the filesystem boundary.
///
/// On Unix keep the raw bytes intact, matching GNU's byte-preserving file-name
/// handling for resolved paths.
pub fn path_to_lisp_file_name(path: &Path) -> LispString {
    #[cfg(unix)]
    {
        LispString::from_unibyte(path.as_os_str().as_bytes().to_vec())
    }

    #[cfg(not(unix))]
    {
        crate::strings_core::plain_str_to_lisp_string(
            &host_path_to_lisp_file_name_string(path),
            true,
        )
    }
}

fn user_homedir_absolute_p(name: &[u8]) -> bool {
    let end = name
        .iter()
        .position(|&b| b == b'\0' || b == b'/')
        .unwrap_or(name.len());
    if end == 0 {
        return false;
    }

    #[cfg(unix)]
    {
        let Ok(user) = CString::new(&name[..end]) else {
            return false;
        };
        let passwd = unsafe { libc::getpwnam(user.as_ptr()) };
        if passwd.is_null() {
            return false;
        }
        let pw_dir = unsafe { (*passwd).pw_dir };
        if pw_dir.is_null() {
            return false;
        }
        unsafe { CStr::from_ptr(pw_dir) }
            .to_bytes()
            .starts_with(b"/")
    }

    #[cfg(not(unix))]
    {
        let _ = name;
        false
    }
}

pub fn file_name_absolute_bytes_p(filename: &[u8]) -> bool {
    #[cfg(windows)]
    {
        if matches!(
            filename,
            [drive, b':', sep, ..] if drive.is_ascii_alphabetic() && (*sep == b'/' || *sep == b'\\')
        ) {
            return true;
        }
        if matches!(filename, [b'\\', ..] | [b'~', b'\\', ..]) {
            return true;
        }
        if matches!(filename, [b'/', b'/', third, ..] if *third != b'/')
            || matches!(filename, [b'\\', b'\\', third, ..] if *third != b'\\')
        {
            return true;
        }
    }
    match filename {
        [b'/', ..] => true,
        [b'~'] => true,
        [b'~', b'/', ..] => true,
        [b'~', rest @ ..] => user_homedir_absolute_p(rest),
        _ => false,
    }
}

fn env_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Byte index of the first embedded absolute file name (`/` followed by an
/// absolute-name start), as GNU's `substitute-in-file-name` trims it.
pub fn embedded_absfilename_start(bytes: &[u8]) -> Option<usize> {
    let mut i = 1usize;
    while i < bytes.len() {
        let is_sep = if cfg!(windows) {
            bytes[i - 1] == b'/' || bytes[i - 1] == b'\\'
        } else {
            bytes[i - 1] == b'/'
        };
        if is_sep && file_name_absolute_bytes_p(&bytes[i..]) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn trim_embedded_absfilename(path: String) -> String {
    let mut current = path;
    loop {
        if let Some(idx) = embedded_absfilename_start(current.as_bytes()) {
            current = current[idx..].to_string();
        } else {
            return current;
        }
    }
}

/// Drop every prefix before an embedded absolute file name (byte form).
pub fn trim_embedded_absfilename_bytes(path: Vec<u8>) -> Vec<u8> {
    let mut current = path;
    loop {
        if let Some(idx) = embedded_absfilename_start(&current) {
            current = current[idx..].to_vec();
        } else {
            return current;
        }
    }
}

/// Substitute environment variables in FILENAME.
/// Mirrors Emacs `substitute-in-file-name` behavior for local path forms.
pub fn substitute_in_file_name(filename: &str) -> String {
    #[cfg(windows)]
    let normalized = dostounix_filename_str(filename);
    #[cfg(windows)]
    let filename = normalized.as_str();
    let bytes = filename.as_bytes();
    let mut out = String::with_capacity(filename.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            // Safe because i is always at a valid UTF-8 boundary.
            let ch = filename[i..]
                .chars()
                .next()
                .expect("index points at valid char boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if i + 1 >= bytes.len() {
            out.push('$');
            i += 1;
            continue;
        }

        match bytes[i + 1] {
            b'$' => {
                out.push('$');
                i += 2;
            }
            b'{' => {
                if let Some(rel_end) = bytes[i + 2..].iter().position(|&b| b == b'}') {
                    let end = i + 2 + rel_end;
                    let var = &filename[i + 2..end];
                    if let Ok(value) = std::env::var(var) {
                        out.push_str(&value);
                    } else {
                        out.push_str(&filename[i..=end]);
                    }
                    i = end + 1;
                } else {
                    // Unclosed ${... keeps '$' literal; rest passes through.
                    out.push('$');
                    i += 1;
                }
            }
            next if env_name_char(next) => {
                let mut end = i + 1;
                while end < bytes.len() && env_name_char(bytes[end]) {
                    end += 1;
                }
                let var = &filename[i + 1..end];
                if let Ok(value) = std::env::var(var) {
                    out.push_str(&value);
                } else {
                    out.push_str(&filename[i..end]);
                }
                i = end;
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }

    trim_embedded_absfilename(out)
}

pub fn substitute_in_file_name_lisp(filename: &LispString) -> LispString {
    #[cfg(unix)]
    {
        let multibyte = filename.is_multibyte();
        let append_env = |out: &mut Vec<u8>, value: &std::ffi::OsStr| {
            let raw = value.as_bytes();
            if multibyte {
                // Convert any non-UTF-8 raw OS bytes to Emacs internal multibyte
                // byte8 sequences so the resulting multibyte LispString stays valid.
                let mut converted = Vec::with_capacity(raw.len());
                let mut slice = raw;
                while !slice.is_empty() {
                    match std::str::from_utf8(slice) {
                        Ok(valid) => {
                            converted.extend_from_slice(valid.as_bytes());
                            break;
                        }
                        Err(err) => {
                            let valid_len = err.valid_up_to();
                            converted.extend_from_slice(&slice[..valid_len]);
                            let bad = slice[valid_len];
                            let mut buf = [0u8; crate::emacs_char::MAX_MULTIBYTE_LENGTH];
                            let len = crate::emacs_char::char_string(
                                crate::emacs_char::byte8_to_char(bad),
                                &mut buf,
                            );
                            converted.extend_from_slice(&buf[..len]);
                            slice = &slice[valid_len + 1..];
                        }
                    }
                }
                out.extend_from_slice(&converted);
            } else {
                out.extend_from_slice(raw);
            }
        };
        let bytes = filename.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0usize;

        while i < bytes.len() {
            if bytes[i] != b'$' {
                out.push(bytes[i]);
                i += 1;
                continue;
            }

            if i + 1 >= bytes.len() {
                out.push(b'$');
                i += 1;
                continue;
            }

            match bytes[i + 1] {
                b'$' => {
                    out.push(b'$');
                    i += 2;
                }
                b'{' => {
                    if let Some(rel_end) = bytes[i + 2..].iter().position(|&b| b == b'}') {
                        let end = i + 2 + rel_end;
                        let var = String::from_utf8_lossy(&bytes[i + 2..end]);
                        if let Some(value) = std::env::var_os(var.as_ref()) {
                            append_env(&mut out, &value);
                        } else {
                            out.extend_from_slice(&bytes[i..=end]);
                        }
                        i = end + 1;
                    } else {
                        out.push(b'$');
                        i += 1;
                    }
                }
                next if env_name_char(next) => {
                    let mut end = i + 1;
                    while end < bytes.len() && env_name_char(bytes[end]) {
                        end += 1;
                    }
                    let var = String::from_utf8_lossy(&bytes[i + 1..end]);
                    if let Some(value) = std::env::var_os(var.as_ref()) {
                        append_env(&mut out, &value);
                    } else {
                        out.extend_from_slice(&bytes[i..end]);
                    }
                    i = end;
                }
                _ => {
                    out.push(b'$');
                    i += 1;
                }
            }
        }

        let trimmed = trim_embedded_absfilename_bytes(out);
        if multibyte {
            LispString::from_emacs_bytes(trimmed)
        } else {
            LispString::from_unibyte(trimmed)
        }
    }

    #[cfg(not(unix))]
    {
        let substituted =
            substitute_in_file_name(&crate::emacs_char::to_utf8_lossy(filename.as_bytes()));
        crate::strings_core::plain_str_to_lisp_string(&substituted, !substituted.is_ascii())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitute_in_file_name_lisp_preserves_multibyte_and_unibyte() {
        let multi = LispString::from_utf8("/tmp/café.el");
        let sub_multi = substitute_in_file_name_lisp(&multi);
        assert!(sub_multi.is_multibyte());
        assert_eq!(sub_multi.as_bytes(), multi.as_bytes());

        #[cfg(unix)]
        {
            let uni = LispString::from_unibyte(vec![b'c', b'a', b'f', 0xE9]);
            let sub_uni = substitute_in_file_name_lisp(&uni);
            assert!(!sub_uni.is_multibyte());
            assert_eq!(sub_uni.as_bytes(), uni.as_bytes());
        }
    }

    #[test]
    fn dostounix_lowercases_leading_drive_and_normalizes_backslashes() {
        assert_eq!(
            dostounix_filename_str(r"C:\Users\alice\AppData\Local\Temp"),
            "c:/Users/alice/AppData/Local/Temp"
        );
        assert_eq!(
            dostounix_filename_str(r"D:\a\neomacs\neomacs\lisp"),
            "d:/a/neomacs/neomacs/lisp"
        );
        assert_eq!(
            dostounix_filename_str("C:/Users/alice/Temp/"),
            "c:/Users/alice/Temp/"
        );
        // UNC and relative paths: convert separators, leave non-drive letters intact.
        assert_eq!(
            dostounix_filename_str(r"\\Server\Share\Dir\File.el"),
            "//Server/Share/Dir/File.el"
        );
        assert_eq!(dostounix_filename_str(r"Sub\Dir\File"), "Sub/Dir/File");
        // Non-leading colon is not a drive letter.
        assert_eq!(dostounix_filename_str(r"foo\C:\bar"), "foo/C:/bar");
        // Non-ASCII UTF-8 bytes pass through intact.
        assert_eq!(
            dostounix_filename_str(r"C:\Users\λ\文档\a.el"),
            "c:/Users/λ/文档/a.el"
        );
    }

    #[test]
    fn windows_host_path_strips_verbatim_prefixes_and_applies_dostounix() {
        assert_eq!(
            windows_host_path_str_to_lisp_file_name(r"\\?\C:\Users\eval\neomacs\etc"),
            "c:/Users/eval/neomacs/etc"
        );
        assert_eq!(
            windows_host_path_str_to_lisp_file_name("//?/C:/Users/eval/neomacs/etc/"),
            "c:/Users/eval/neomacs/etc/"
        );
        assert_eq!(
            windows_host_path_str_to_lisp_file_name(r"\\?\UNC\server\share\neomacs\etc"),
            "//server/share/neomacs/etc"
        );
        assert_eq!(
            windows_host_path_str_to_lisp_file_name("//?/UNC/server/share/neomacs/etc"),
            "//server/share/neomacs/etc"
        );
        assert_eq!(
            windows_host_path_str_to_lisp_file_name(r"D:\a\neomacs\neomacs\lisp"),
            "d:/a/neomacs/neomacs/lisp"
        );
    }

    #[test]
    fn unixtodos_lowercases_drive_swaps_slashes_and_preserves_verbatim_and_surrogates() {
        let mut bytes = b"C:/Windows/System32/cmd.exe".to_vec();
        unixtodos_filename_bytes(&mut bytes);
        assert_eq!(bytes, b"c:\\Windows\\System32\\cmd.exe");

        // GNU sys_spawnve does NOT strip `//?/` / `\\?\`; slashes become `\`.
        let mut verbatim: Vec<u16> = "//?/C:/Users/eval/cmd.exe".encode_utf16().collect();
        unixtodos_filename_units(&mut verbatim);
        assert_eq!(
            String::from_utf16(&verbatim).unwrap(),
            r"\\?\C:\Users\eval\cmd.exe"
        );

        // WTF-8 unpaired surrogates pass through losslessly.
        let mut wtf8: Vec<u16> = "D:/dir/".encode_utf16().collect();
        wtf8.push(0xD800);
        wtf8.extend("/bin.exe".encode_utf16());
        unixtodos_filename_units(&mut wtf8);
        let mut expected: Vec<u16> = r"d:\dir\".encode_utf16().collect();
        expected.push(0xD800);
        expected.extend(r"\bin.exe".encode_utf16());
        assert_eq!(wtf8, expected);

        // GNU create_child dir loop swaps `/` -> `\` without altering drive case.
        let mut cwd: Vec<u16> = "C:/Users/eval/work".encode_utf16().collect();
        swap_unix_slashes_to_dos_units(&mut cwd);
        assert_eq!(String::from_utf16(&cwd).unwrap(), r"C:\Users\eval\work");

        // GNU emacs_dir slash helper preserves drive letter case.
        assert_eq!(
            windows_emacs_dir_slashes_str(r"C:\Users\eval\neomacs\cmdproxy.exe"),
            "C:/Users/eval/neomacs/cmdproxy.exe"
        );
    }
}
