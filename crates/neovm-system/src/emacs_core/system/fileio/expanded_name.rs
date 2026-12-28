//! File names that went through `expand-file-name`, and the handler calls
//! made on them.
//!
//! GNU's file primitives share one preamble: call `Fexpand_file_name`, which
//! may itself run a file name handler, then look up the handler for the
//! operation on the *result* (`src/fileio.c`, e.g. `Fcopy_file` at 2304-2316).
//! [`ExpandedFileName`] has no other constructor and [`call_file_handler`]
//! takes nothing else, so an operation cannot look up its handler with the
//! name as the caller spelled it.

use neovm_value::error::{EvalResult, Flow};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::Value;

use super::{
    NativeFileRoots, builtin_directory_name_p, builtin_expand_file_name,
    builtin_file_name_nondirectory, expect_lisp_string_strict,
    find_file_name_handler_lisp_for_eval,
};

/// A string returned by `expand-file-name`.
///
/// It is the same Lisp object the expansion returned, as in GNU, so a handler
/// receives that object with its text properties.  Creating one needs a
/// [`NativeFileRoots`] scope, which keeps the string alive while later
/// handlers run Lisp.
#[derive(Clone, Copy, Debug)]
pub(super) struct ExpandedFileName(Value);

impl ExpandedFileName {
    /// `Fexpand_file_name (NAME, DIRECTORY)`.
    pub(super) fn expand(
        roots: &mut NativeFileRoots<'_>,
        name: Value,
        directory: Value,
    ) -> Result<Self, Flow> {
        let expanded = builtin_expand_file_name(roots.context(), &[name, directory])?;
        expect_lisp_string_strict(&expanded)?;
        roots.root_value(expanded);
        Ok(Self(expanded))
    }

    /// GNU `expand_cp_target` (`src/fileio.c:714-725`): a NEWNAME that is a
    /// directory name means SOURCE's last component in that directory.
    pub(super) fn copy_target(
        roots: &mut NativeFileRoots<'_>,
        source: Value,
        newname: Value,
    ) -> Result<Self, Flow> {
        if builtin_directory_name_p(&[newname])?.is_nil() {
            return Self::expand(roots, newname, Value::NIL);
        }
        let last_component = builtin_file_name_nondirectory(roots.context(), &[source])?;
        roots.root_value(last_component);
        Self::expand(roots, last_component, newname)
    }

    pub(super) fn value(self) -> Value {
        self.0
    }

    /// A native copy of the characters.
    pub(super) fn text(self) -> LispString {
        self.0
            .as_lisp_string()
            .expect("ExpandedFileName::expand checked that this is a string")
            .clone()
    }
}

/// The operations whose handler is looked up on expanded names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(super) enum FileOperation {
    AddNameToFile,
    CopyFile,
    MakeSymbolicLink,
    RenameFile,
}

impl FileOperation {
    fn symbol(self) -> Value {
        Value::from_sym_id(intern(self.into()))
    }
}

/// Call the handler for OPERATION on the first of NAMES that has one, with
/// ARGS after the operation.  `None` means that no name has a handler and the
/// caller must do the work itself.
pub(super) fn call_file_handler(
    roots: &mut NativeFileRoots<'_>,
    operation: FileOperation,
    names: &[ExpandedFileName],
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    let eval = roots.context();
    let symbol = operation.symbol();
    for name in names {
        let handler = {
            let text = eval.expect_lisp_string(name.value())?;
            find_file_name_handler_lisp_for_eval(eval, text, symbol)
        };
        if !handler.is_nil() {
            let mut call = Vec::with_capacity(args.len() + 1);
            call.push(symbol);
            call.extend_from_slice(args);
            let result: EvalResult = eval.funcall_general(handler, call);
            return result.map(Some);
        }
    }
    Ok(None)
}
