//! Text from outside Lisp: the command line, the environment, file names, the
//! user database.
//!
//! The system hands over bytes, and nothing promises that they are UTF-8.  A
//! Rust `String` can hold them only after replacing or refusing the ones that
//! are not, and by then Lisp can no longer get the original back: a file whose
//! name has such a byte cannot be opened, and a child process gets a changed
//! variable.  [`ForeignBytes`] keeps the bytes and offers no way to a `String`.
//! It leaves as a Lisp string, in one of the ways GNU has for a C string:
//!
//! - [`ForeignBytes::into_unibyte`] is `build_unibyte_string`: the bytes as
//!   they are.  GNU uses it before Lisp knows the coding system of the locale;
//!   `startup.el` decodes the value later.
//! - [`ForeignBytes::into_string_by_content`] is `build_string`: multibyte when
//!   the bytes are valid non-ASCII text, and the bytes as they are otherwise.
//! - Decoding, `DECODE_FILE` and `code_convert_string_norecord`, needs the
//!   evaluator's coding systems.  It takes [`ForeignBytes::as_bytes`].

use std::ffi::{CStr, OsStr};
use std::path::Path;

use crate::heap_types::LispString;
use crate::value::Value;

/// Bytes from outside Lisp that are not decoded yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ForeignBytes(Vec<u8>);

impl ForeignBytes {
    pub fn from_c_str(text: &CStr) -> Self {
        Self(text.to_bytes().to_vec())
    }

    /// The bytes of a string of the operating system.  Windows has 16-bit
    /// units instead; they become the internal encoding of Lisp text, in which
    /// an unpaired surrogate is a character like any other.
    pub fn from_os_str(text: &OsStr) -> Self {
        std::cfg_select! {
            windows => {
                use std::os::windows::ffi::OsStrExt;
                let mut bytes = Vec::with_capacity(text.len());
                for unit in char::decode_utf16(text.encode_wide()) {
                    let character =
                        unit.map_or_else(|lone| u32::from(lone.unpaired_surrogate()), u32::from);
                    let mut buffer = [0; crate::emacs_char::MAX_MULTIBYTE_LENGTH];
                    let length = crate::emacs_char::char_string(character, &mut buffer);
                    bytes.extend_from_slice(&buffer[..length]);
                }
                Self(bytes)
            }
            unix => {
                use std::os::unix::ffi::OsStrExt;
                Self(text.as_bytes().to_vec())
            }
            _ => {
                Self(text.as_encoded_bytes().to_vec())
            }
        }
    }

    /// The name that Lisp has for a file of the host: `/` separates the
    /// directories on every system, and a Windows name has no `\\?\` prefix.
    pub fn from_host_path(path: &Path) -> Self {
        std::cfg_select! {
            windows => {
                match path.to_str() {
                    Some(_) => Self(
                        crate::system_vocab::file_names::host_path_to_lisp_file_name_string(path)
                            .into_bytes(),
                    ),
                    None => {
                        let mut name = Self::from_os_str(path.as_os_str());
                        crate::system_vocab::file_names::dostounix_filename_bytes(&mut name.0);
                        name
                    }
                }
            }
            _ => {
                Self::from_os_str(path.as_os_str())
            }
        }
    }

    /// The name as the name of a directory: it ends in `/`.
    #[must_use]
    pub fn as_directory(mut self) -> Self {
        if !self.0.ends_with(b"/") {
            self.0.push(b'/');
        }
        self
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// GNU `build_unibyte_string`: the bytes as they are.
    pub fn into_unibyte(self) -> LispString {
        LispString::from_unibyte(self.0)
    }

    /// GNU `build_string`: multibyte when the bytes are valid non-ASCII text,
    /// and the bytes as they are otherwise.
    pub fn into_string_by_content(self) -> LispString {
        LispString::from_auto_emacs_bytes(self.0)
    }

    /// [`Self::into_unibyte`] as a Lisp object.
    pub fn into_unibyte_value(self) -> Value {
        Value::heap_string(self.into_unibyte())
    }

    /// [`Self::into_string_by_content`] as a Lisp object.
    pub fn into_value_by_content(self) -> Value {
        Value::heap_string(self.into_string_by_content())
    }

    /// A message of the system where no evaluator is at hand to decode it with
    /// `locale-coding-system`: UTF-8 text, ASCII too, is multibyte, as after
    /// GNU's decoding, and other bytes stay as they are.
    pub fn into_system_message(self) -> LispString {
        match std::str::from_utf8(&self.0) {
            Ok(text) => LispString::from_utf8(text),
            Err(_) => self.into_unibyte(),
        }
    }

    /// [`Self::into_system_message`] as a Lisp object.
    pub fn into_system_message_value(self) -> Value {
        Value::heap_string(self.into_system_message())
    }
}

impl From<Vec<u8>> for ForeignBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<&str> for ForeignBytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<String> for ForeignBytes {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

impl PartialEq<str> for ForeignBytes {
    fn eq(&self, other: &str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<&str> for ForeignBytes {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

#[cfg(test)]
#[path = "foreign_bytes/tests/foreign_bytes_test.rs"]
mod tests;
