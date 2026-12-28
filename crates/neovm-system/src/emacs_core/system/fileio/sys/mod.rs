//! Platform abstraction layer for `fileio`.
//!
//! All OS-specific filesystem operations (POSIX syscalls, Apple ACL /
//! `_PC_CASE_SENSITIVE` probes, Windows `FILE_WRITE_ATTRIBUTES` / symlinks /
//! DOS-NT filename normalization, and non-Unix fallbacks) are selected here
//! via `std::cfg_select!` so `fileio/mod.rs` stays free of inline OS `#[cfg]`
//! branches.

std::cfg_select! {
    unix => {
        mod unix;
        mod unix_copy;
        pub(super) use unix::*;
        pub(super) use unix_copy::copy_local_file;
    }
    windows => {
        mod non_unix;
        mod windows;
        pub(super) use windows::*;
    }
    _ => {
        mod non_unix;
        mod fallback;
        pub(super) use fallback::*;
    }
}

/// Strongly-typed error from platform Trash operations.
///
/// Keeps mapped POSIX errnos distinct from unmapped OS/Foundation descriptions
/// so the Lisp boundary never silently collapses a descriptive platform error
/// into generic `EIO`.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TrashError {
    Posix(crate::emacs_core::errno::Errno),
    Foundation { message: String },
}

std::cfg_select! {
    target_os = "macos" => {
        mod apple_trash;
        pub(super) use apple_trash::move_to_trash;
    }
    _ => {}
}

std::cfg_select! {
    windows => {
        use neovm_value::system_vocab::file_names::dostounix_filename_bytes;

        pub(super) const SHOULD_REDISPATCH_EXPANDED_HANDLER: bool = false;

        pub(super) fn is_directory_separator_byte(byte: u8) -> bool {
            byte == b'/' || byte == b'\\'
        }

        pub(super) fn normalize_directory_separators(bytes: &mut [u8]) {
            dostounix_filename_bytes(bytes);
        }

        pub(super) fn normalize_directory_separators_if_changed(bytes: &[u8]) -> Option<Vec<u8>> {
            let mut normalized = bytes.to_vec();
            dostounix_filename_bytes(&mut normalized);
            (normalized != bytes).then_some(normalized)
        }

        /// GNU `file_name_directory` (fileio.c) treats the drive `:` as a
        /// directory boundary under DOS_NT: the directory of a drive-relative
        /// name (`c:` or `c:foo`, with no slash) is the drive `c:`, so it never
        /// returns nil for one.
        pub(super) fn drive_prefix_directory(bytes: &[u8]) -> Option<Vec<u8>> {
            if matches!(bytes, [drive, b':', ..] if drive.is_ascii_alphabetic()) {
                let mut drive_bytes = bytes[..2].to_vec();
                dostounix_filename_bytes(&mut drive_bytes);
                Some(drive_bytes)
            } else {
                None
            }
        }

        pub(super) fn is_drive_root_slash(bytes: &[u8], len: usize) -> bool {
            len > 2 && bytes[len - 2] == b':'
        }

        // DOS_NT additionally handles drive/UNC, /: escape, separator and
        // downcase rules.  Keep the existing allocating Windows native path;
        // a Unix spelling predicate cannot establish its identity contract.
        pub(super) fn expand_file_name_can_return_working_name(_bytes: &[u8]) -> bool {
            false
        }
    }
    _ => {
        pub(super) const SHOULD_REDISPATCH_EXPANDED_HANDLER: bool = true;

        pub(super) fn is_directory_separator_byte(byte: u8) -> bool {
            byte == b'/'
        }

        pub(super) fn normalize_directory_separators(_bytes: &mut [u8]) {}

        pub(super) fn normalize_directory_separators_if_changed(_bytes: &[u8]) -> Option<Vec<u8>> {
            None
        }

        pub(super) fn drive_prefix_directory(_bytes: &[u8]) -> Option<Vec<u8>> {
            None
        }

        pub(super) fn is_drive_root_slash(_bytes: &[u8], _len: usize) -> bool {
            false
        }

        // GNU fileio.c:1301-1371 returns the current working NAME only when
        // the absolute spelling needs no normalization.  Equal output bytes do
        // not imply this path: Unix `/..` is normalized into a fresh string
        // with the same bytes.
        pub(super) fn expand_file_name_can_return_working_name(bytes: &[u8]) -> bool {
            if bytes.first() != Some(&b'/') {
                return false;
            }
            for (index, byte) in bytes.iter().enumerate() {
                if *byte != b'/' {
                    continue;
                }
                let rest = &bytes[index + 1..];
                if rest == b"."
                    || rest.starts_with(b"./")
                    || rest == b".."
                    || rest.starts_with(b"../")
                    || (rest.first() == Some(&b'/')
                        && (index != 0 || rest.get(1) == Some(&b'/')))
                {
                    return false;
                }
            }
            true
        }
    }
}

std::cfg_select! {
    target_vendor = "apple" => {
        mod apple_acl;
        pub(super) const HAS_NATIVE_ACL: bool = true;
        use apple_acl::copy_permissions;
        pub(super) use apple_acl::{native_file_acl, native_set_file_acl};
    }
    _ => {
        #[cfg(unix)]
        use unix::copy_permissions;

        /// GNU `USE_ACL` is absent here (the Linux oracle reference GNU is
        /// built without libacl and compiles `#if USE_ACL` out of `Ffile_acl`
        /// and `Fset_file_acl`), so callers return nil after the arity check.
        pub(super) const HAS_NATIVE_ACL: bool = false;

        pub(super) fn native_file_acl(
            _filename: &neovm_value::heap_types::LispString,
            _path: &std::path::Path,
        ) -> neovm_value::error::EvalResult {
            Ok(neovm_value::value::Value::NIL)
        }

        pub(super) fn native_set_file_acl(
            _filename: &neovm_value::heap_types::LispString,
            _path: &std::path::Path,
            _acl_string: &neovm_value::value::Value,
        ) -> neovm_value::error::EvalResult {
            Ok(neovm_value::value::Value::NIL)
        }
    }
}
