//! GNU-compatible executable lookup shared by asynchronous and synchronous
//! subprocess creation.
//!
//! GNU owns this behavior in one deep module, `openp` (`src/lread.c`), used by
//! both `make-process` and `call-process`.  Keeping the lookup here prevents the
//! two Rust callers from growing subtly different path expansion, suffix,
//! file-name encoding (`ENCODE_FILE`), and errno rules.

use super::{lisp_string_to_os_string, os_str_to_lisp_string, signal_file_errno, sys};
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind, list_to_vec};
use std::ffi::OsString;
use std::path::PathBuf;

/// The two GNU callers share search semantics but intentionally differ for a
/// leading system-absolute program name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutableLookupMode {
    /// `Fmake_process` accepts an absolute non-directory path directly; the
    /// eventual spawn owns existence/access errors (`process.c:2028-2046`).
    MakeProcess,
    /// `Fcall_process` always asks `openp` to verify X_OK first
    /// (`callproc.c:519-526`).
    CallProcess,
}

/// An executable path that has passed through `ENCODE_FILE`
/// (`file-name-coding-system`) and OS lookup verification.
///
/// Keeping `os_path` private guarantees that subprocess spawn sites only
/// receive executable paths that have crossed GNU's `ENCODE_FILE` boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedExecutable {
    os_path: super::super::fileio::EncodedOsPath,
}

impl ResolvedExecutable {
    pub(crate) fn into_os_string(self) -> OsString {
        self.os_path.into_path_buf().into_os_string()
    }

    pub(crate) fn to_encoded_lisp_bytes(&self) -> LispString {
        os_str_to_lisp_string(self.os_path.as_os_str())
    }
}

/// Frozen Lisp-visible search inputs consumed by GNU `openp`, with text
/// properties stripped and all list elements copied into plain `LispString`s
/// so no untraced GC `Value`s exist across `ENCODE_FILE` hooks.
#[derive(Clone, Debug)]
pub(crate) struct ExecutableSearch {
    bases: Vec<SearchBase>,
    suffixes: Vec<LispString>,
    default_directory: Option<LispString>,
    home_directory: Option<Vec<u8>>,
}

enum ProgramLocation<'a> {
    SystemAbsolute(&'a LispString),
    SearchPath(&'a LispString),
}

impl<'a> ProgramLocation<'a> {
    fn classify(program: &'a LispString) -> Self {
        let path = PathBuf::from(lisp_string_to_os_string(program));
        if path.is_absolute() {
            Self::SystemAbsolute(program)
        } else {
            // In GNU process.c, `~` is not system-absolute and therefore goes
            // through `openp`; `expand-file-name` resolves it against HOME.
            Self::SearchPath(program)
        }
    }
}

#[derive(Clone, Debug)]
enum SearchBase {
    DefaultDirectory,
    ExecPath(LispString),
}

/// Strip text properties while preserving multibyte vs unibyte representation
/// (GNU `openp` copies only string bytes and representation, never text
/// properties, `src/lread.c:1853-1869`).
fn plain_lisp_name(text: &LispString) -> LispString {
    if text.is_multibyte() {
        LispString::from_emacs_bytes(text.as_bytes().to_vec())
    } else {
        LispString::from_unibyte(text.as_bytes().to_vec())
    }
}

impl ExecutableSearch {
    fn capture_search_plan(eval: &Context, program: &LispString) -> Result<Self, Flow> {
        let suffixes = parse_exec_suffixes(eval.visible_variable_value_or_nil("exec-suffixes"))?;
        let bases = parse_search_bases(eval.visible_variable_value_or_nil("exec-path"), program)?;
        Ok(Self {
            bases,
            suffixes,
            default_directory: super::visible_default_directory_lisp(eval)
                .map(|dir| plain_lisp_name(&dir)),
            home_directory: super::super::fileio::home_directory_for_expand_file_name(eval),
        })
    }

    /// Resolve `program` using GNU `openp` semantics, encoding every candidate
    /// path through `file-name-coding-system` (`ENCODE_FILE`) before touching
    /// the OS filesystem.
    pub(crate) fn resolve_in_context(
        eval: &mut Context,
        program: &LispString,
        mode: ExecutableLookupMode,
    ) -> Result<ResolvedExecutable, Flow> {
        let mut roots = super::super::fileio::NativeFileRoots::enter(eval);
        roots.root_string_properties(program);

        let searchable_program = match (mode, ProgramLocation::classify(program)) {
            (ExecutableLookupMode::MakeProcess, ProgramLocation::SystemAbsolute(program)) => {
                let unquoted = strip_slash_colon(program);
                let os_path = super::super::fileio::encode_file_path(roots.context(), &unquoted)?;
                if os_path.is_dir() {
                    return Err(signal(
                        "error",
                        vec![Value::string(
                            "Specified program for new process is a directory",
                        )],
                    ));
                }
                return Ok(ResolvedExecutable { os_path });
            }
            (ExecutableLookupMode::CallProcess, ProgramLocation::SystemAbsolute(program)) => {
                let unquoted = strip_slash_colon(program);
                let os_path = super::super::fileio::encode_file_path(roots.context(), &unquoted)?;
                return resolve_absolute_call_process(program, os_path);
            }
            (_, ProgramLocation::SearchPath(program)) => program,
        };

        let search = Self::capture_search_plan(roots.context(), program)?;
        let mut last_errno = libc::ENOENT;

        for base in &search.bases {
            let default_directory = match base {
                SearchBase::DefaultDirectory => search.default_directory.as_ref(),
                SearchBase::ExecPath(directory) => Some(directory),
            };
            let Some(default_directory) = default_directory else {
                continue;
            };

            let expanded = super::super::fileio::expand_file_name_lisp_with_home(
                searchable_program,
                Some(default_directory),
                search.home_directory.as_deref(),
            );
            let expanded = strip_slash_colon(&expanded);
            for suffix in &search.suffixes {
                let candidate_lisp = expanded.concat(suffix);
                let candidate_path =
                    super::super::fileio::encode_file_path(roots.context(), &candidate_lisp)?;
                match sys::executable_path_access(&candidate_path) {
                    Ok(()) => {
                        return Ok(ResolvedExecutable {
                            os_path: candidate_path,
                        });
                    }
                    failure => record_lookup_errno(&mut last_errno, failure),
                }
            }
        }

        Err(lookup_error(program, last_errno))
    }
}

fn parse_exec_suffixes(exec_suffixes: Value) -> Result<Vec<LispString>, Flow> {
    if exec_suffixes.is_nil() {
        return Ok(vec![LispString::from_unibyte(Vec::new())]);
    }

    let suffix_values =
        list_to_vec(&exec_suffixes).ok_or_else(|| signal_wrong_type_string(exec_suffixes))?;
    suffix_values
        .iter()
        .map(|value| {
            neovm_eval::emacs_core::builtins::expect_lisp_string(value).map(plain_lisp_name)
        })
        .collect()
}

fn parse_search_bases(exec_path: Value, program: &LispString) -> Result<Vec<SearchBase>, Flow> {
    if exec_path.is_nil() {
        return Ok(vec![SearchBase::DefaultDirectory]);
    }

    let entries = list_to_vec(&exec_path).ok_or_else(|| lookup_error(program, libc::ENOENT))?;
    Ok(entries
        .iter()
        .filter_map(|entry| match entry.kind() {
            ValueKind::Nil => Some(SearchBase::DefaultDirectory),
            ValueKind::String => entry
                .as_lisp_string()
                .map(|dir| SearchBase::ExecPath(plain_lisp_name(dir))),
            _ => None,
        })
        .collect())
}

fn strip_slash_colon(name: &LispString) -> LispString {
    super::super::fileio::lisp_string_strip_ascii_prefix(name, b"/:")
        .unwrap_or_else(|| plain_lisp_name(name))
}

fn resolve_absolute_call_process(
    program: &LispString,
    os_path: super::super::fileio::EncodedOsPath,
) -> Result<ResolvedExecutable, Flow> {
    let mut last_errno = libc::ENOENT;
    match sys::executable_path_access(&os_path) {
        Ok(()) => Ok(ResolvedExecutable { os_path }),
        failure => {
            record_lookup_errno(&mut last_errno, failure);
            Err(lookup_error(program, last_errno))
        }
    }
}

fn signal_wrong_type_string(value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("stringp"), value],
    )
}

fn lookup_error(program: &LispString, errno: libc::c_int) -> Flow {
    signal_file_errno(
        "Searching for program",
        Value::heap_string(program.clone()),
        errno,
    )
}

fn record_lookup_errno(last_errno: &mut libc::c_int, result: Result<(), libc::c_int>) {
    if let Err(errno) = result
        && errno != libc::ENOENT
        && errno != libc::ENOTDIR
    {
        *last_errno = errno;
    }
}
