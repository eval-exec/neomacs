//! The part of `copy-file` that runs when no file name handler takes the call.

#[cfg(unix)]
use std::io;
use std::path::Path;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

use super::overwrite::ExistingTarget;
#[cfg(unix)]
use super::signal_file_action_error_value;
use super::{get_file_errno_data_from_errno, sys};
use crate::emacs_core::errno::Errno;

/// The KEEP-TIME argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CopyTimestamps {
    /// nil: the copy is as new as the call.
    Refresh,
    Preserve,
}

/// The PRESERVE-UID-GID argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CopyOwnership {
    CurrentUser,
    Preserve,
}

/// The PRESERVE-PERMISSIONS argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CopyPermissions {
    /// nil: a new file gets the source's mode less the umask, and an existing
    /// file keeps its own.
    Default,
    /// Copy the whole mode, and the ACL where Neomacs supports one.
    Preserve,
}

macro_rules! from_optional_argument {
    ($($policy:ident { nil => $absent:ident }),+ $(,)?) => {
        $(impl From<Value> for $policy {
            fn from(argument: Value) -> Self {
                if argument.is_nil() { Self::$absent } else { Self::Preserve }
            }
        })+
    };
}
from_optional_argument!(
    CopyTimestamps { nil => Refresh },
    CopyOwnership { nil => CurrentUser },
    CopyPermissions { nil => Default },
);

/// One local copy: both names, how the system spells them, and the options.
#[derive(Clone, Copy, Debug)]
pub(super) struct LocalCopy<'a> {
    pub(super) source: &'a LispString,
    pub(super) source_path: &'a Path,
    pub(super) target: &'a LispString,
    pub(super) target_path: &'a Path,
    pub(super) existing: ExistingTarget,
    pub(super) timestamps: CopyTimestamps,
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "GNU w32_copy_file ignores it too")
    )]
    pub(super) ownership: CopyOwnership,
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "it asks for the ACL, and this build has no ACL support"
        )
    )]
    pub(super) permissions: CopyPermissions,
}

impl LocalCopy<'_> {
    pub(super) const QUESTION: &'static str = "copy to it";

    pub(super) fn run(self, eval: &mut Context) -> Result<(), Flow> {
        sys::copy_local_file(eval, self)
    }

    /// `report_file_error (ACTION, file)`.
    #[cfg(unix)]
    pub(super) fn source_error(&self, action: &str, error: io::Error) -> Flow {
        signal_file_action_error_value(error, action, Value::heap_string(self.source.clone()))
    }

    /// `report_file_error (ACTION, newname)`.
    #[cfg(unix)]
    pub(super) fn target_error(&self, action: &str, error: io::Error) -> Flow {
        signal_file_action_error_value(error, action, Value::heap_string(self.target.clone()))
    }

    /// `report_file_error (ACTION, list2 (file, newname))`.
    #[cfg(not(unix))]
    pub(super) fn both_error(&self, action: &str, errno: Errno) -> Flow {
        get_file_errno_data_from_errno(
            errno,
            action,
            vec![
                Value::heap_string(self.source.clone()),
                Value::heap_string(self.target.clone()),
            ],
        )
    }

    /// `report_file_errno ("Non-regular file", file, ERRNO)`.
    #[cfg(unix)]
    pub(super) fn not_a_regular_file(&self, errno: Errno) -> Flow {
        get_file_errno_data_from_errno(
            errno,
            "Non-regular file",
            vec![Value::heap_string(self.source.clone())],
        )
    }

    /// The error number is zero, so the text is the C library's `strerror (0)`.
    #[cfg(unix)]
    pub(super) fn same_file(&self) -> Flow {
        get_file_errno_data_from_errno(
            Errno::new(0),
            "Input and output files are the same",
            vec![
                Value::heap_string(self.source.clone()),
                Value::heap_string(self.target.clone()),
            ],
        )
    }

    pub(super) fn cannot_set_date(&self) -> Flow {
        signal(
            LispCondition::FileDateError,
            vec![
                Value::string("Cannot set file date"),
                Value::heap_string(self.target.clone()),
            ],
        )
    }
}
