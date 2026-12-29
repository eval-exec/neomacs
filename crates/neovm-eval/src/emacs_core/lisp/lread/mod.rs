//! Reader-internals builtins: read, read-from-string,
//! eval-buffer, eval-region, read-char, read-event, read-char-exclusive,
//! get-load-suffixes, locate-file, locate-file-internal, read-coding-system,
//! read-non-nil-coding-system.

use neovm_edit::buffer::EmacsByteRange;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_max_args, expect_min_args};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{intern, resolve_sym_lisp_string};
use neovm_value::value::*;

mod readevalloop;

pub(crate) use readevalloop::SourceCoverage;
use readevalloop::{FormValues, ReadRegion};

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn expect_integer_or_marker_in_buffers(
    buffers: &neovm_edit::buffer::BufferManager,
    value: &Value,
) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ if neovm_edit::emacs_core::marker::is_marker(value) => {
            neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(buffers, value)
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *value],
        )),
    }
}

fn lread_string_text(value: &Value) -> Option<String> {
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

#[doc(hidden)]
pub fn expect_lisp_string(value: &Value) -> Result<LispString, Flow> {
    match value.kind() {
        ValueKind::String => Ok(value.as_lisp_string().expect("checked string").clone()),
        ValueKind::Symbol(id) => Ok(resolve_sym_lisp_string(id).clone()),
        ValueKind::Nil => Ok(LispString::from_unibyte(b"nil".to_vec())),
        ValueKind::T => Ok(LispString::from_unibyte(b"t".to_vec())),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

/// Open the interpreter scope GNU `readevalloop' gives every evaluated stream
/// (`src/lread.c', after `specbind (Qstandard_input, ...)').
///
/// `internal-interpreter-environment' starts afresh as `(t)' or nil, and
/// `macroexp--dynvars' is specbound to its current value.  Eager
/// macroexpansion records each top-level `defvar' of the stream in
/// `macroexp--dynvars'; the binding keeps those names local to the stream.
/// Without it every source file a load pulls in leaks its variable names into
/// its caller, and `eval-and-compile' (byte-run.el) then captures all of them
/// as the environment of each interpreted closure it builds -- closures that a
/// byte-compiled file can embed as constants.
///
/// Both bindings live on the specpdl above `scope_count'; the caller unwinds
/// them with the rest of its scope.
pub(crate) fn enter_readevalloop_scope(
    eval: &mut super::eval::Context,
    scope_count: usize,
    lexical_binding: bool,
) -> Result<(), Flow> {
    eval.specpdl.push(super::eval::SpecBinding::LexicalEnv {
        old_lexenv: eval.lexenv,
    });
    eval.lexenv = if lexical_binding {
        Value::list(vec![Value::T])
    } else {
        Value::NIL
    };
    let dynvars = eval.visible_variable_value_or_nil("macroexp--dynvars");
    eval.try_specbind_or_unwind_to(scope_count, intern("macroexp--dynvars"), dynvars)
}

// ---------------------------------------------------------------------------
// Eval-dependent builtins
// ---------------------------------------------------------------------------

fn map_eval_error_to_flow(err: neovm_value::error::EvalError) -> Flow {
    neovm_value::error::flow_from_eval_error(err)
}

/// The first two lines of the accessible part, where the `lexical-binding`
/// cookie is: on the first line, or on the second after a `#!` line.
fn cookie_lines(buffer: &neovm_edit::buffer::Buffer) -> LispString {
    let accessible = buffer.accessible_emacs_byte_region();
    let mut end = accessible.start();
    let mut newlines = 0;
    while end < accessible.end() && newlines < 2 {
        if buffer.emacs_byte_at_pos(end) == Some(b'\n') {
            newlines += 1;
        }
        end = neovm_edit::buffer::EmacsBytePos::new(end.get() + 1);
    }
    buffer.buffer_substring_lisp_string_range(EmacsByteRange::new(accessible.start(), end))
}

fn resolve_eval_buffer_id_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    arg: Option<&Value>,
) -> Result<neovm_edit::buffer::BufferId, Flow> {
    match arg {
        None => Ok(buffers
            .current_buffer()
            .map(|b| b.id())
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?),
        Some(v) if v.is_nil() => Ok(buffers
            .current_buffer()
            .map(|b| b.id())
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?),
        Some(v) if v.is_buffer() => Ok(v.as_buffer_id().unwrap()),
        Some(v) if v.is_string() => Ok({
            let name = lread_string_text(v).expect("checked string");
            buffers
                .find_buffer_by_name(&name)
                .ok_or_else(|| signal("error", vec![Value::string("No such buffer")]))?
        }),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *other],
        )),
    }
}

/// Bind `eval-buffer-list` and `standard-output` as `eval-buffer` and
/// `eval-region` do.
fn bind_evaluation_of_buffer(
    eval: &mut super::eval::Context,
    count: usize,
    buffer: Value,
    standard_output: Value,
) -> Result<(), Flow> {
    let buffers = eval.visible_variable_value_or_nil("eval-buffer-list");
    eval.try_specbind_or_unwind_to(
        count,
        intern("eval-buffer-list"),
        Value::cons(buffer, buffers),
    )?;
    eval.try_specbind_or_unwind_to(count, intern("standard-output"), standard_output)
}

/// `(eval-buffer &optional BUFFER PRINTFLAG FILENAME UNIBYTE DO-ALLOW-PRINT)`
///
/// Evaluate the accessible part of BUFFER (GNU `Feval_buffer`,
/// `src/lread.c:2360-2420`).
#[doc(hidden)]
pub fn builtin_eval_buffer(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_max_args("eval-buffer", args, 5)?;
    let argument = |index: usize| args.get(index).copied().unwrap_or(Value::NIL);
    let buffer_id = resolve_eval_buffer_id_in_state(&eval.edit.buffers, args.first())?;
    let (printflag, do_allow_print) = (argument(1), argument(4));
    let standard_output = if printflag.is_nil() && do_allow_print.is_nil() {
        Value::symbol("symbolp")
    } else {
        printflag
    };
    let source_name = if argument(2).is_nil() {
        eval.edit
            .buffers
            .get(buffer_id)
            .map_or(Value::NIL, |buffer| buffer.file_name_value())
    } else {
        argument(2)
    };

    let count = eval.specpdl.len();
    let roots = eval.save_specpdl_roots();
    let result = (|| {
        let buffer_value = Value::make_buffer(buffer_id);
        eval.push_specpdl_root(source_name);
        bind_evaluation_of_buffer(eval, count, buffer_value, standard_output)?;
        eval.record_save_excursion();
        bind_lexical_binding_of_buffer(eval, count, buffer_id)?;
        // GNU sets the point of BUFFER, which need not be the current buffer.
        if let Some(buffer) = eval.edit.buffers.get_mut(buffer_id) {
            let start = buffer.accessible_emacs_byte_region().start();
            buffer.goto_emacs_byte_pos(start);
        }
        readevalloop::ReadEvalLoop {
            buffer: buffer_id,
            source_name,
            values: FormValues::from_printflag(printflag),
            read_function: None,
            region: ReadRegion::FromPoint,
        }
        .run(eval)
    })();
    let result = eval.unbind_to_with_result(count, result);
    eval.restore_specpdl_roots(roots);
    result
}

/// Bind `lexical-binding` to what the cookie of the buffer says, unless the
/// buffer has its own value.
fn bind_lexical_binding_of_buffer(
    eval: &mut super::eval::Context,
    count: usize,
    buffer_id: neovm_edit::buffer::BufferId,
) -> Result<(), Flow> {
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return Ok(());
    };
    let has_own_value = buffer
        .get_buffer_local_binding("lexical-binding")
        .and_then(|binding| binding.as_value())
        .is_some();
    if has_own_value {
        return Ok(());
    }
    let source = cookie_lines(buffer);
    let lexical_binding = super::load::source_lexical_binding_for_lisp_source(
        eval,
        &source,
        Some(Value::make_buffer(buffer_id)),
    )
    .map_err(map_eval_error_to_flow)?;
    eval.try_specbind_or_unwind_to(
        count,
        intern("lexical-binding"),
        Value::bool_val(lexical_binding),
    )
}

/// `(eval-region START END &optional PRINTFLAG READ-FUNCTION)`
///
/// Evaluate the forms between START and END in the current buffer (GNU
/// `Feval_region`, `src/lread.c:2422-2456`).
#[doc(hidden)]
pub fn builtin_eval_region(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("eval-region", args, 2)?;
    expect_max_args("eval-region", args, 4)?;
    let argument = |index: usize| args.get(index).copied().unwrap_or(Value::NIL);
    let (start, end, printflag, read_function) =
        (argument(0), argument(1), argument(2), argument(3));
    let (buffer_id, source_name) = {
        let buffer = eval
            .edit
            .buffers
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        (buffer.id(), buffer.file_name_value())
    };
    let standard_output = if printflag.is_nil() {
        Value::symbol("symbolp")
    } else {
        printflag
    };

    let count = eval.specpdl.len();
    let roots = eval.save_specpdl_roots();
    let result = (|| {
        for &argument in args {
            eval.push_specpdl_root(argument);
        }
        bind_evaluation_of_buffer(eval, count, Value::make_buffer(buffer_id), standard_output)?;
        readevalloop::ReadEvalLoop {
            buffer: buffer_id,
            source_name,
            values: FormValues::from_printflag(printflag),
            read_function: Some(read_function).filter(|function| !function.is_nil()),
            region: if start.is_nil() {
                ReadRegion::FromPoint
            } else {
                ReadRegion::Between { start, end }
            },
        }
        .run(eval)
    })();
    let result = eval.unbind_to_with_result(count, result);
    eval.restore_specpdl_roots(roots);
    result
}

/// GNU `readevalloop' skips whitespace and comments and breaks on EOF *before*
/// invoking the reader (src/lread.c:2272-2288), so the reader is called exactly
/// once per form and a trailing newline never provokes an extra end-of-file
/// read.  Returns false when only whitespace and comments remain.
fn skip_to_next_form_in_buffer(
    buffer: &mut neovm_edit::buffer::Buffer,
    end_byte: neovm_edit::buffer::EmacsBytePos,
) -> bool {
    loop {
        let pos = buffer.point_emacs_byte_pos();
        if pos >= end_byte {
            return false;
        }
        let Some(ch) = buffer.char_at_emacs_byte_pos(pos) else {
            return false;
        };
        let Some(len) = buffer.char_after_emacs_byte_len(pos) else {
            return false;
        };
        match ch {
            ';' => {
                buffer.goto_emacs_byte_pos(pos.add_len(len));
                // `while ((c = readchar (&source)) != '\n' && c != -1);`
                loop {
                    let pos = buffer.point_emacs_byte_pos();
                    if pos >= end_byte {
                        return false;
                    }
                    let (Some(ch), Some(len)) = (
                        buffer.char_at_emacs_byte_pos(pos),
                        buffer.char_after_emacs_byte_len(pos),
                    ) else {
                        return false;
                    };
                    buffer.goto_emacs_byte_pos(pos.add_len(len));
                    if ch == '\n' {
                        break;
                    }
                }
            }
            // The exact set GNU treats as inter-form whitespace, NO-BREAK SPACE
            // included (src/lread.c:2285-2286).
            ' ' | '\t' | '\n' | '\u{c}' | '\r' | '\u{a0}' => {
                buffer.goto_emacs_byte_pos(pos.add_len(len));
            }
            _ => return true,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// `(get-load-suffixes)`
///
/// Return a list of suffixes that `load` tries when searching for files.
/// GNU lread.c: combines `load-suffixes` with `load-file-rep-suffixes`.
#[doc(hidden)]
pub fn builtin_get_load_suffixes(
    vars: crate::emacs_core::eval::VariableView<'_>,
    buf: Option<&neovm_edit::buffer::Buffer>,
    args: &[Value],
) -> EvalResult {
    expect_max_args("get-load-suffixes", &args, 0)?;
    Ok(Value::list(
        super::load::LoadSuffixPlan::from_buffer(vars, buf)?.required_values(),
    ))
}

/// The dynamic-module file suffixes of one platform.
///
/// GNU decides these at configure time (configure.ac) and every user reads the
/// same two macros:
///
/// ```text
/// case $opsys in
///   cygwin|mingw32) DYNAMIC_LIB_SUFFIX=".dll" ;;
///   darwin)         DYNAMIC_LIB_SUFFIX=".dylib" ;;
///   *)              DYNAMIC_LIB_SUFFIX=".so" ;;
/// esac
/// case "${opsys}" in
///   darwin) DYNAMIC_LIB_SECONDARY_SUFFIX='.so' ;;
///   *)      DYNAMIC_LIB_SECONDARY_SUFFIX='' ;;
/// esac
/// ```
///
/// macOS is the only platform with a SECONDARY suffix, and dropping it is not
/// cosmetic: module builds there routinely emit `.so` (emacs-libvterm writes
/// `vterm-module.so`), so without it `load` neither finds the file nor
/// recognises it as a module (neomacs#193).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(test, feature = "test-support"))]
pub struct ModuleSuffixes {
    /// GNU `MODULES_SUFFIX`, also the value of `module-file-suffix`.
    pub(crate) primary: &'static str,
    /// GNU `MODULES_SECONDARY_SUFFIX`, absent on every platform but darwin.
    pub(crate) secondary: Option<&'static str>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) struct ModuleSuffixes {
    /// GNU `MODULES_SUFFIX`, also the value of `module-file-suffix`.
    pub(crate) primary: &'static str,
    /// GNU `MODULES_SECONDARY_SUFFIX`, absent on every platform but darwin.
    pub(crate) secondary: Option<&'static str>,
}

/// Read surfaces for the moved lread oracle (peer #1005 field remediation):
/// every field is `pub(crate)` in every arm; the oracle reads the suffixes
/// through these getters instead of the fields.
#[cfg(any(test, feature = "test-support"))]
impl ModuleSuffixes {
    /// Copied primary `MODULES_SUFFIX`.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn primary_for_test(&self) -> &'static str {
        self.primary
    }

    /// Copied secondary `MODULES_SECONDARY_SUFFIX`.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn secondary_for_test(&self) -> Option<&'static str> {
        self.secondary
    }
}

/// GNU's configure-time `case $opsys`, as a function of the OS so every platform
/// can be tested from any host (`std::env::consts::OS` naming).
pub(crate) fn module_suffixes_for_os(os: &str) -> ModuleSuffixes {
    match os {
        "macos" | "ios" => ModuleSuffixes {
            primary: ".dylib",
            secondary: Some(".so"),
        },
        "windows" => ModuleSuffixes {
            primary: ".dll",
            secondary: None,
        },
        _ => ModuleSuffixes {
            primary: ".so",
            secondary: None,
        },
    }
}

impl ModuleSuffixes {
    /// Whether `candidate` ends with one of GNU's module suffixes.
    ///
    /// GNU Fget_load_suffixes tests both `MODULES_SUFFIX` and
    /// `MODULES_SECONDARY_SUFFIX` with `suffix_p` (src/lread.c:971-979), so
    /// on darwin the `.so` secondary suffix is a module suffix just as
    /// `.dylib` is.  Testing only the primary leaves the secondary's
    /// compressed representations in `get-load-suffixes`.
    #[doc(hidden)]
    pub fn matches(&self, candidate: &[u8]) -> bool {
        candidate.ends_with(self.primary.as_bytes())
            || self
                .secondary
                .is_some_and(|secondary| candidate.ends_with(secondary.as_bytes()))
    }
}

/// The suffixes of the platform this build runs on.
pub(crate) fn module_suffixes() -> ModuleSuffixes {
    module_suffixes_for_os(std::env::consts::OS)
}

pub(crate) fn module_file_suffix() -> &'static str {
    module_suffixes().primary
}

/// The startup value of `load-suffixes` for an OS.
///
/// GNU (syms_of_lread) starts from `(".elc" ".el")`, conses `MODULES_SUFFIX` and
/// then `MODULES_SECONDARY_SUFFIX`, so on darwin the secondary suffix is tried
/// FIRST: `(".so" ".dylib" ".elc" ".el")`.
pub(crate) fn load_suffixes_startup_values_for_os(os: &str) -> Vec<&'static str> {
    let suffixes = module_suffixes_for_os(os);
    let mut values = Vec::with_capacity(4);
    values.extend(suffixes.secondary);
    values.push(suffixes.primary);
    values.push(".elc");
    values.push(".el");
    values
}

/// The startup value of `dynamic-library-suffixes` for an OS.
///
/// GNU conses the secondary suffix unconditionally, so a platform without one
/// still reports an empty string in the list (GNU 31 on GNU/Linux: `(".so" "")`).
pub(crate) fn dynamic_library_suffixes_for_os(os: &str) -> Vec<&'static str> {
    let suffixes = module_suffixes_for_os(os);
    vec![suffixes.primary, suffixes.secondary.unwrap_or("")]
}

/// Whether `path` names a dynamic module on `os` -- GNU's
/// `suffix_p (found, MODULES_SUFFIX) || suffix_p (found, MODULES_SECONDARY_SUFFIX)`
/// (src/lread.c), which decides whether `load` dlopens the file or reads it as
/// Lisp.
pub(crate) fn path_has_module_suffix_for_os(path: &str, os: &str) -> bool {
    let suffixes = module_suffixes_for_os(os);
    path.ends_with(suffixes.primary)
        || suffixes
            .secondary
            .is_some_and(|secondary| path.ends_with(secondary))
}

/// `(locate-file FILENAME PATH &optional SUFFIXES PREDICATE)`
///
/// Search PATH for FILENAME with each suffix in SUFFIXES.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_locate_file(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("locate-file", &args, 2)?;
    expect_max_args("locate-file", &args, 4)?;
    let filename = expect_lisp_string(&args[0])?;
    let path = parse_path_argument(&args[1])?;
    let suffixes = if args.len() > 2 {
        parse_suffixes_argument(&args[2])?
    } else {
        Vec::new()
    };
    let predicate = match args.get(3).copied() {
        Some(predicate) => Some(normalize_locate_file_public_predicate(eval, predicate)?),
        None => None,
    };
    Ok(
        match locate_file_with_path_and_suffixes(
            eval,
            &filename,
            &path,
            &suffixes,
            predicate.as_ref(),
        )? {
            Some(found) => Value::heap_string(found),
            None => Value::NIL,
        },
    )
}

/// `(locate-file-internal FILENAME PATH SUFFIXES &optional PREDICATE)`
///
/// Internal variant of `locate-file`; currently uses the same lookup behavior.
#[doc(hidden)]
pub fn builtin_locate_file_internal(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("locate-file-internal", &args, 2)?;
    expect_max_args("locate-file-internal", &args, 4)?;
    let filename = expect_lisp_string(&args[0])?.clone();
    let path = parse_path_argument(&args[1])?;
    // GNU Emacs: SUFFIXES is optional (nil when omitted)
    let suffixes = if args.len() > 2 {
        parse_suffixes_argument(&args[2])?
    } else {
        Vec::new()
    };
    let mut roots = crate::emacs_core::eval::data::file_coding::FileCodingRoots::enter(eval);
    roots.root_slice(args);
    Ok(
        match locate_file_with_path_and_suffixes(
            roots.context(),
            &filename,
            &path,
            &suffixes,
            args.get(3),
        )? {
            Some(found) => Value::heap_string(found),
            None => Value::NIL,
        },
    )
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn expect_list(value: &Value) -> Result<Vec<Value>, Flow> {
    list_to_vec(value).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *value],
        )
    })
}

fn parse_path_argument(value: &Value) -> Result<Vec<LispString>, Flow> {
    let mut path = Vec::new();
    let Some(entries) = list_to_vec(value) else {
        return Ok(path);
    };
    for entry in entries {
        match entry.kind() {
            ValueKind::Nil => path.push(LispString::from_unibyte(b".".to_vec())),
            ValueKind::String => path.push(entry.as_lisp_string().expect("checked string").clone()),
            _ => {}
        }
    }
    Ok(path)
}

fn parse_suffixes_argument(value: &Value) -> Result<Vec<LispString>, Flow> {
    let mut suffixes = Vec::new();
    for entry in expect_list(value)? {
        match entry.kind() {
            ValueKind::Nil => suffixes.push(LispString::from_unibyte(Vec::new())),
            ValueKind::String => {
                suffixes.push(entry.as_lisp_string().expect("checked string").clone())
            }
            _other => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), entry],
                ));
            }
        }
    }
    Ok(suffixes)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn normalize_locate_file_public_predicate(
    eval: &mut super::eval::Context,
    predicate: Value,
) -> Result<Value, Flow> {
    if predicate.is_nil() {
        return Ok(predicate);
    }

    let functionp = crate::emacs_core::builtins::builtin_functionp_1(eval, predicate)?.is_truthy();
    if matches!(predicate.kind(), ValueKind::Symbol(_)) && !functionp {
        return Ok(access_mask_from_predicate_symbols(&[predicate]));
    }
    if predicate.is_cons()
        && !functionp
        && let Some(items) = list_to_vec(&predicate)
    {
        return Ok(access_mask_from_predicate_symbols(&items));
    }
    Ok(predicate)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn access_mask_from_predicate_symbols(items: &[Value]) -> Value {
    let mut mask = 0;
    for item in items {
        if eq_value(item, &Value::symbol("executable")) {
            mask |= 1;
        }
        if eq_value(item, &Value::symbol("writable")) {
            mask |= 2;
        }
        if eq_value(item, &Value::symbol("readable")) {
            mask |= 4;
        }
    }
    Value::fixnum(mask)
}

fn locate_file_with_path_and_suffixes(
    eval: &mut super::eval::Context,
    filename: &LispString,
    path: &[LispString],
    suffixes: &[LispString],
    predicate: Option<&Value>,
) -> Result<Option<LispString>, Flow> {
    let effective_suffixes: Vec<LispString> = if suffixes.is_empty() {
        vec![LispString::from_unibyte(Vec::new())]
    } else {
        suffixes.to_vec()
    };

    let absolute =
        neovm_value::system_vocab::file_names::file_name_absolute_bytes_p(filename.as_bytes());
    if absolute || path.is_empty() {
        let expanded = locate_file_expand_name(eval, filename, None)?;
        for suffix in &effective_suffixes {
            let candidate_lisp = append_lisp_file_name_suffix(&expanded, suffix);
            if candidate_matches_openp(eval, predicate, &candidate_lisp)? {
                return Ok(Some(candidate_lisp));
            }
        }
        return Ok(None);
    }

    for dir in path {
        let base = locate_file_expand_name(eval, filename, Some(dir))?;
        for suffix in &effective_suffixes {
            let candidate_lisp = append_lisp_file_name_suffix(&base, suffix);
            if candidate_matches_openp(eval, predicate, &candidate_lisp)? {
                return Ok(Some(candidate_lisp));
            }
        }
    }

    Ok(None)
}

fn locate_file_expand_name(
    eval: &mut super::eval::Context,
    name: &LispString,
    default_dir: Option<&LispString>,
) -> Result<LispString, Flow> {
    let name_val = Value::heap_string(name.clone());
    let expanded = match default_dir {
        Some(dir) => crate::emacs_core::eval::lifecycle::expand_file_name_entry(
            eval,
            &[name_val, Value::heap_string(dir.clone())],
        )?,
        None => crate::emacs_core::eval::lifecycle::expand_file_name_entry(eval, &[name_val])?,
    };
    Ok(expanded
        .as_lisp_string()
        .expect("expand-file-name should return a string")
        .clone())
}

fn append_lisp_file_name_suffix(base: &LispString, suffix: &LispString) -> LispString {
    let mut bytes = base.as_bytes().to_vec();
    bytes.extend_from_slice(suffix.as_bytes());
    if base.is_multibyte() || suffix.is_multibyte() {
        LispString::from_emacs_bytes(bytes)
    } else {
        LispString::from_unibyte(bytes)
    }
}

fn candidate_matches_openp(
    eval: &mut super::eval::Context,
    predicate: Option<&Value>,
    candidate: &LispString,
) -> Result<bool, Flow> {
    // GNU `openp' encodes the candidate before it opens or tests it.
    let path = crate::emacs_core::eval::data::file_coding::encode_file_path(eval, candidate)?;
    let Some(predicate) = predicate else {
        return Ok(readable_non_directory_candidate(&path));
    };
    if predicate.is_nil() {
        return Ok(readable_non_directory_candidate(&path));
    }
    if predicate.is_t() {
        return Ok(readable_non_directory_candidate(&path));
    }

    if let Some(mask) = predicate.as_fixnum() {
        return Ok(integer_access_predicate_matches(&path, mask));
    }

    let result = eval.funcall_general(*predicate, vec![Value::heap_string(candidate.clone())])?;
    if result.is_nil() {
        return Ok(false);
    }
    if eq_value(&result, &Value::symbol("dir-ok")) {
        return Ok(true);
    }
    Ok(!candidate_is_directory(&path))
}

fn readable_non_directory_candidate(path: &std::path::Path) -> bool {
    match std::fs::File::open(&path).and_then(|file| file.metadata()) {
        Ok(meta) => !meta.is_dir(),
        Err(_) => false,
    }
}

fn candidate_is_directory(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn integer_access_predicate_matches(path: &std::path::Path, mask: i64) -> bool {
    if std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mut mode = 0;
        if (mask & 1) != 0 {
            mode |= libc::X_OK;
        }
        if (mask & 2) != 0 {
            mode |= libc::W_OK;
        }
        if (mask & 4) != 0 {
            mode |= libc::R_OK;
        }
        unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
    }
    #[cfg(not(unix))]
    {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(_) => return false,
        };
        if (mask & 2) != 0 && meta.permissions().readonly() {
            return false;
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A1 test-surface rows (post-split option A): additive accessors for tests
/// re-homed into core, all downwards-only under `test-support`. Public types
/// only; no product visibility change except the feature-gated ModuleSuffixes
/// definition above (the peer-signed type row).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    use super::*;

    pub fn builtin_locate_file(
        eval: &mut super::super::eval::Context,
        args: &[neovm_value::value::Value],
    ) -> neovm_value::error::EvalResult {
        super::builtin_locate_file(eval, args)
    }

    pub fn module_suffixes() -> ModuleSuffixes {
        super::module_suffixes()
    }

    pub fn module_suffixes_for_os(os: &str) -> ModuleSuffixes {
        super::module_suffixes_for_os(os)
    }

    pub fn module_file_suffix() -> &'static str {
        super::module_file_suffix()
    }

    pub fn dynamic_library_suffixes_for_os(os: &str) -> Vec<&'static str> {
        super::dynamic_library_suffixes_for_os(os)
    }

    pub fn load_suffixes_startup_values_for_os(os: &str) -> Vec<&'static str> {
        super::load_suffixes_startup_values_for_os(os)
    }

    pub fn path_has_module_suffix_for_os(path: &str, os: &str) -> bool {
        super::path_has_module_suffix_for_os(path, os)
    }
}
