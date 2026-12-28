//! What a file command does when its target already exists.

use std::fs;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind};

use super::encode_file_path;

/// The OK-IF-ALREADY-EXISTS argument of `copy-file`, `rename-file`,
/// `add-name-to-file` and `make-symbolic-link`.
///
/// The interactive specs of these commands pass an integer, so an integer is
/// not consent: it asks the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExistingTarget {
    /// nil: signal `file-already-exists`.
    Refuse,
    /// An integer: ask with `yes-or-no-p`.
    Ask,
    /// Anything else: replace the target.
    Replace,
}

impl From<Value> for ExistingTarget {
    fn from(ok_if_already_exists: Value) -> Self {
        match ok_if_already_exists.kind() {
            ValueKind::Nil => Self::Refuse,
            ValueKind::Fixnum(_) => Self::Ask,
            _ => Self::Replace,
        }
    }
}

impl ExistingTarget {
    /// Return if the target may be replaced; otherwise signal.
    pub(super) fn permit_replacing(
        self,
        eval: &mut Context,
        target: &LispString,
        existence: TargetExistence,
        question: &str,
    ) -> Result<(), Flow> {
        let consent = match self {
            Self::Refuse => OverwriteConsent::Never,
            Self::Ask => OverwriteConsent::YesOrNoP,
            Self::Replace => return Ok(()),
        };
        confirm_overwrite(eval, target, existence, question, consent)
    }
}

/// Whether the caller already knows that the target exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TargetExistence {
    /// A system call just failed with EEXIST.
    Known,
    /// Nobody has looked yet: check without following a symbolic link.
    Unchecked,
}

/// Who may agree to overwrite an existing file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OverwriteConsent {
    Never,
    YesOrNoP,
    YOrNP,
}

/// GNU `barf_or_query_if_file_exists` (`src/fileio.c:2187-2222`).
///
/// ABSNAME is an expanded name.  When it exists, ask "File ABSNAME already
/// exists; QUESTION anyway? " or signal `file-already-exists`.  A directory
/// found by the check here signals `file-error` instead.
pub(super) fn confirm_overwrite(
    eval: &mut Context,
    absname: &LispString,
    existence: TargetExistence,
    question: &str,
    consent: OverwriteConsent,
) -> Result<(), Flow> {
    // Make the name's Lisp string only when signaling: the question below runs
    // Lisp, and a string held across it would need a root.
    let refusal = |condition: LispCondition, message: &str| {
        signal(
            condition,
            vec![Value::string(message), Value::heap_string(absname.clone())],
        )
    };

    match existence {
        TargetExistence::Known => {}
        TargetExistence::Unchecked => {
            match fs::symlink_metadata(encode_file_path(eval, absname)?) {
                Ok(metadata) if metadata.is_dir() => {
                    return Err(refusal(LispCondition::FileError, "File is a directory"));
                }
                Ok(_) => {}
                Err(_) => return Ok(()),
            }
        }
    }

    let predicate = match consent {
        OverwriteConsent::Never => None,
        OverwriteConsent::YesOrNoP => Some("yes-or-no-p"),
        OverwriteConsent::YOrNP => Some("y-or-n-p"),
    };
    let agreed = match predicate {
        None => false,
        Some(predicate) => {
            let mut prompt = b"File ".to_vec();
            prompt.extend_from_slice(absname.as_bytes());
            prompt.extend_from_slice(b" already exists; ");
            prompt.extend_from_slice(question.as_bytes());
            prompt.extend_from_slice(b" anyway? ");
            let prompt = if absname.is_multibyte() {
                LispString::from_emacs_bytes(prompt)
            } else {
                LispString::from_unibyte(prompt)
            };
            eval.apply(Value::symbol(predicate), vec![Value::heap_string(prompt)])?
                .is_truthy()
        }
    };
    if agreed {
        Ok(())
    } else {
        Err(refusal(
            LispCondition::FileAlreadyExists,
            "File already exists",
        ))
    }
}
