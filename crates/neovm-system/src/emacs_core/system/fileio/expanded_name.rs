//! File names that went through `expand-file-name`, and the handler calls
//! made on them.
//!
//! GNU's file primitives share one preamble: call `Fexpand_file_name`, which
//! may itself run a file name handler, then look up the handler for the
//! operation on the *result* (`src/fileio.c`, e.g. `Fcopy_file` at 2304-2316).
//! [`ExpandedFileName`] has no other constructor and [`call_file_handler`]
//! takes nothing else, so an operation cannot look up its handler with the
//! name as the caller spelled it.

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::file_coding::EncodedOsPath;
use neovm_value::error::{EvalResult, Flow};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::Value;

use super::{
    NativeFileRoots, builtin_directory_file_name, builtin_directory_name_p,
    builtin_expand_file_name, builtin_file_name_nondirectory, expect_lisp_string_strict,
    file_name_directory_separator_byte, find_file_name_handler_lisp_for_eval,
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

    /// Expand NAME the way the primitive's GNU source does.
    pub(super) fn expand_as(
        roots: &mut NativeFileRoots<'_>,
        name: Value,
        expansion: NameExpansion,
    ) -> Result<Self, Flow> {
        match expansion {
            NameExpansion::Plain => Self::expand(roots, name, Value::NIL),
            NameExpansion::InBufferDirectory => {
                let directory = roots
                    .context()
                    .visible_variable_value_or_nil("default-directory");
                Self::expand(roots, name, directory)
            }
            NameExpansion::WithoutFinalSlash => {
                let expanded = Self::expand(roots, name, Value::NIL)?;
                if has_removable_final_slash(expanded.text().as_bytes()) {
                    expanded.directory_file_name(roots)
                } else {
                    Ok(expanded)
                }
            }
        }
    }

    /// `Fdirectory_file_name` of this name, which may call its handler.
    pub(super) fn directory_file_name(self, roots: &mut NativeFileRoots<'_>) -> Result<Self, Flow> {
        let name = builtin_directory_file_name(roots.context(), &[self.0])?;
        expect_lisp_string_strict(&name)?;
        roots.root_value(name);
        Ok(Self(name))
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

    /// Encode this expanded file name through GNU `ENCODE_FILE` into a typed
    /// [`EncodedOsPath`].
    #[allow(dead_code)]
    pub(super) fn encode(self, roots: &mut NativeFileRoots<'_>) -> Result<EncodedOsPath, Flow> {
        let name = self.text();
        EncodedOsPath::encode(roots.context(), &name)
    }
}

/// How a primitive expands its file name argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NameExpansion {
    /// `Fexpand_file_name (name, Qnil)`.
    Plain,
    /// `Fexpand_file_name (name, BVAR (current_buffer, directory))`.  The
    /// result is the same, but a handler for `expand-file-name` is told the
    /// directory.
    InBufferDirectory,
    /// `expand_and_dir_to_file (name)` (`src/fileio.c:2164-2177`).
    WithoutFinalSlash,
}

/// Whether NAME ends in a slash and is not a root directory.
fn has_removable_final_slash(name: &[u8]) -> bool {
    let [.., before, last] = name else {
        return false;
    };
    file_name_directory_separator_byte(*last) && !(cfg!(windows) && *before == b':')
}

/// The operations whose handler is looked up on expanded names.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum FileOperation {
    AccessFile,
    AddNameToFile,
    CopyFile,
    #[allow(dead_code)] // used by macOS `system-move-file-to-trash`
    DeleteDirectory,
    #[allow(dead_code)] // used by macOS `system-move-file-to-trash`
    DeleteFile,
    DirectoryFiles,
    DirectoryFilesAndAttributes,
    FileAccessibleDirectoryP,
    FileAcl,
    FileDirectoryP,
    FileExecutableP,
    FileExistsP,
    FileModes,
    FileNameCaseInsensitiveP,
    FileNewerThanFileP,
    FileReadableP,
    FileRegularP,
    FileSelinuxContext,
    FileSymlinkP,
    FileSystemInfo,
    FileWritableP,
    InsertFileContents,
    MakeSymbolicLink,
    RenameFile,
    SetFileAcl,
    SetFileModes,
    SetFileSelinuxContext,
    SetFileTimes,
    SetVisitedFileModtime,
}

impl FileOperation {
    pub(super) fn name(self) -> &'static str {
        self.into()
    }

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

/// A primitive that works on one file: expand NAME, let its handler for
/// OPERATION answer with ARGS after the expanded name, or else run LOCAL on
/// that name.
pub(super) fn operate_on_file(
    eval: &mut Context,
    operation: FileOperation,
    expansion: NameExpansion,
    name: Value,
    args: &[Value],
    local: impl FnOnce(&mut Context, LispString) -> EvalResult,
) -> EvalResult {
    let mut roots = NativeFileRoots::enter(eval);
    roots.root_value(name);
    for arg in args {
        roots.root_value(*arg);
    }
    let expanded = ExpandedFileName::expand_as(&mut roots, name, expansion)?;
    let mut call = Vec::with_capacity(args.len() + 1);
    call.push(expanded.value());
    call.extend_from_slice(args);
    match call_file_handler(&mut roots, operation, &[expanded], &call)? {
        Some(answer) => Ok(answer),
        None => local(roots.context(), expanded.text()),
    }
}

/// Result of running GNU's expand-then-dispatch preamble for a multi-argument
/// file operation such as `directory-files`, `directory-files-and-attributes`,
/// or `system-move-file-to-trash`.
#[doc(hidden)]
pub enum ExpandedFileOperation {
    Handled(Value),
    Local { expanded_filename: Value },
}

/// Mirror GNU's per-operation preamble through [`ExpandedFileName`]: run
/// `Fexpand_file_name` first (rooting arguments and result across Lisp
/// handlers), then invoke the operation handler with the expanded name and its
/// full DEFUN arglist padded to `arity`.
#[doc(hidden)]
pub fn expand_file_operation(
    eval: &mut Context,
    operation: FileOperation,
    args: &[Value],
    arity: usize,
) -> Result<ExpandedFileOperation, Flow> {
    let first = *args
        .first()
        .expect("file operation arity must be validated before expansion");
    debug_assert!(first.as_lisp_string().is_some());
    let mut roots = NativeFileRoots::enter(eval);
    for arg in args {
        roots.root_value(*arg);
    }
    let expanded = ExpandedFileName::expand(&mut roots, first, Value::NIL)?;
    let mut call = Vec::with_capacity(arity.max(args.len()));
    call.push(expanded.value());
    call.extend_from_slice(&args[1..]);
    while call.len() < arity {
        call.push(Value::NIL);
    }
    Ok(
        if let Some(result) = call_file_handler(&mut roots, operation, &[expanded], &call)? {
            ExpandedFileOperation::Handled(result)
        } else {
            ExpandedFileOperation::Local {
                expanded_filename: expanded.value(),
            }
        },
    )
}
