//! Canonical host-path resolution seam.
//!
//! On Windows, `std::fs::canonicalize` returns extended-length verbatim paths
//! (`\\?\C:\...`, `\\?\UNC\server\share\...`). When those reach Lisp variables
//! (`data-directory`, `exec-directory`, `shell-file-name`, `load-path`,
//! `pdumper-stats`) they surface as `//?/C:/...`, which GNU Emacs never
//! produces and which breaks `locate-file`, `load-theme`, and child spawns.
//!
//! [`canonicalize_host_path`] is the production entry point for
//! `fs::canonicalize`. `architecture_canonicalize_host_path_guard` scans
//! product crate sources for a raw `canonicalize` ident. On Windows the seam
//! simplifies a verbatim path back to the plain Win32 form only when that
//! form round-trips (< `MAX_PATH`, no component over 255 UTF-16 units, no
//! reserved device names, no trailing `.` or `' '`, no `.`/`..` or invalid
//! characters), using lossless UTF-16 code units so WTF-8 unpaired surrogates
//! are never mangled. A rootless `\\?\C:` stays verbatim because bare `C:`
//! is drive-relative. `\\?\UNC\...` simplifies to `\\server\share\...` under
//! those checks; dunce 1.0.5 strips only `VerbatimDisk` prefixes.

use std::io;
use std::path::{Path, PathBuf};

/// Windows `MAX_PATH` (260 UTF-16 code units including the trailing NUL).
#[cfg(any(windows, test))]
const WIN32_MAX_PATH_UNITS: usize = 260;

#[cfg(any(windows, test))]
const VERBATIM_PREFIX_UNITS: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];

#[cfg(any(windows, test))]
const VERBATIM_UNC_PREFIX_UNITS: [u16; 8] = [
    b'\\' as u16,
    b'\\' as u16,
    b'?' as u16,
    b'\\' as u16,
    b'U' as u16,
    b'N' as u16,
    b'C' as u16,
    b'\\' as u16,
];

#[cfg(any(windows, test))]
fn is_ascii_alpha_u16(u: u16) -> bool {
    (b'A' as u16..=b'Z' as u16).contains(&u) || (b'a' as u16..=b'z' as u16).contains(&u)
}

#[cfg(any(windows, test))]
fn is_reserved_windows_device_name(component: &[u16]) -> bool {
    // Win32 checks the stem before the first '.', stripping trailing spaces.
    let mut stem = match component.iter().position(|&u| u == b'.' as u16) {
        Some(dot) => &component[..dot],
        None => component,
    };
    while let Some((&last, init)) = stem.split_last() {
        if last == b' ' as u16 {
            stem = init;
        } else {
            break;
        }
    }
    if !(3..=4).contains(&stem.len()) {
        return false;
    }
    let mut ascii = [0u8; 4];
    for (dst, &u) in ascii.iter_mut().zip(stem.iter()) {
        if u > 0x7F {
            return false;
        }
        *dst = (u as u8).to_ascii_uppercase();
    }
    match &ascii[..stem.len()] {
        b"CON" | b"PRN" | b"AUX" | b"NUL" => true,
        [b'C', b'O', b'M', d] | [b'L', b'P', b'T', d] if (b'1'..=b'9').contains(d) => true,
        _ => false,
    }
}

#[cfg(any(windows, test))]
fn component_is_safe_plain_win32(component: &[u16]) -> bool {
    if component.is_empty() || component.len() > 255 {
        return false;
    }
    if component == [b'.' as u16] || component == [b'.' as u16, b'.' as u16] {
        return false;
    }
    if matches!(component.last().copied(), Some(u) if u == b'.' as u16 || u == b' ' as u16) {
        return false;
    }
    for &u in component {
        if u < 0x20
            || matches!(
                u,
                0x22 /* '"' */
                    | 0x2A /* '*' */
                    | 0x2F /* '/' */
                    | 0x3A /* ':' */
                    | 0x3C /* '<' */
                    | 0x3E /* '>' */
                    | 0x3F /* '?' */
                    | 0x7C /* '|' */
            )
        {
            return false;
        }
    }
    !is_reserved_windows_device_name(component)
}

#[cfg(any(windows, test))]
fn components_are_safe_plain_win32(mut tail: &[u16]) -> bool {
    // Allow a single trailing directory separator on directory paths.
    if tail.last().copied() == Some(b'\\' as u16) {
        tail = &tail[..tail.len() - 1];
    }
    if tail.is_empty() {
        return true;
    }
    tail.split(|&u| u == b'\\' as u16)
        .all(component_is_safe_plain_win32)
}

/// Pure UTF-16 implementation of Windows verbatim-prefix simplification.
///
/// Returns `Some(simplified)` only when the plain Win32 path is guaranteed to
/// refer to the same file as the verbatim input (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share\...` -> `\\server\share\...`). Returns `None` when
/// the path is not a drive/UNC verbatim path, is a rootless `\\?\C:`, or
/// requires verbatim syntax (`>= MAX_PATH`, a component over 255 UTF-16
/// units, reserved device name, trailing dot/space, `.`/`..`, or invalid
/// Win32 characters).
#[cfg(any(windows, test))]
pub(crate) fn simplify_windows_verbatim_units(units: &[u16]) -> Option<Vec<u16>> {
    if let Some(rest) = units.strip_prefix(&VERBATIM_UNC_PREFIX_UNITS) {
        // Need `server\share` (at least two non-empty components).
        let first_sep = rest.iter().position(|&u| u == b'\\' as u16)?;
        let server = &rest[..first_sep];
        let after_server = &rest[first_sep + 1..];
        let (share, tail) = match after_server.iter().position(|&u| u == b'\\' as u16) {
            Some(sep) => (&after_server[..sep], &after_server[sep + 1..]),
            None => (after_server, &[][..]),
        };
        if !component_is_safe_plain_win32(server)
            || !component_is_safe_plain_win32(share)
            || !components_are_safe_plain_win32(tail)
        {
            return None;
        }
        let mut simplified = Vec::with_capacity(2 + rest.len());
        simplified.push(b'\\' as u16);
        simplified.push(b'\\' as u16);
        simplified.extend_from_slice(rest);
        if simplified.len() >= WIN32_MAX_PATH_UNITS {
            return None;
        }
        return Some(simplified);
    }

    let rest = units.strip_prefix(&VERBATIM_PREFIX_UNITS)?;
    if rest.len() < 2 || !is_ascii_alpha_u16(rest[0]) || rest[1] != b':' as u16 {
        return None;
    }
    // `\\?\C:` has no root separator. Bare `C:` is drive-relative (the
    // process cwd on that drive). Leave the verbatim form alone.
    if rest.len() == 2 || rest[2] != b'\\' as u16 {
        return None;
    }
    let tail = &rest[3..];
    if rest.len() >= WIN32_MAX_PATH_UNITS || !components_are_safe_plain_win32(tail) {
        return None;
    }
    Some(rest.to_vec())
}

/// Losslessly simplify a Windows `\\?\` verbatim `PathBuf` when safe.
#[cfg(windows)]
pub fn simplify_windows_verbatim_path(path: PathBuf) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    match simplify_windows_verbatim_units(&units) {
        Some(simplified) => PathBuf::from(OsString::from_wide(&simplified)),
        None => path,
    }
}

/// Canonicalize `path` on the host filesystem, stripping the Windows `\\?\`
/// verbatim prefix when the plain Win32 path round-trips identically.
///
/// This is the sanctioned production entry point for `fs::canonicalize`
/// (guarded by `architecture_canonicalize_host_path_guard`).
pub fn canonicalize_host_path(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let canonical = std::fs::canonicalize(path)?;
        Ok(simplify_windows_verbatim_path(canonical))
    }

    #[cfg(not(windows))]
    {
        std::fs::canonicalize(path)
    }
}

#[cfg(test)]
#[path = "tests/host_path_test.rs"]
mod tests;
