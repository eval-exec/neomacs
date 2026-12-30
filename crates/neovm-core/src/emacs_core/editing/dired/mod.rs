//! Directory and file attribute builtins for the Elisp interpreter.
//!
//! Provides dired-related primitives:
//! - `directory-files-and-attributes`
//! - `file-name-completion`, `file-name-all-completions`
//! - `file-attributes`, `file-attributes-lessp`
//! - `system-users`, `system-groups`

use super::error::{EvalResult, Flow, signal};
use super::eval::Context;
use super::intern::intern;
use super::timefns::{LispTimeOutput, make_lisp_time};
use super::value::*;
use crate::emacs_core::error::LispCondition;
use crate::emacs_core::error::expect_args_range;
use crate::heap_types::LispString;
use neovm_value::system_vocab::errno::Errno;
use std::collections::VecDeque;
use std::fs;

mod completion;
mod file_identity;

pub(crate) use completion::{builtin_file_name_all_completions, builtin_file_name_completion};

#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr)]
enum FileIdFormat {
    #[strum(serialize = "integer")]
    Integer,
    #[strum(serialize = "string")]
    String,
}

impl FileIdFormat {
    fn from_id_format_arg(arg: Option<&Value>) -> Self {
        let Some(value) = arg else {
            return Self::Integer;
        };
        if value.is_nil() {
            return Self::Integer;
        }
        value
            .as_bare_symbol_name()
            .and_then(|name| name.parse::<Self>().ok())
            .unwrap_or(Self::String)
    }

    fn ids_as_strings(self) -> bool {
        matches!(self, Self::String)
    }
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn expect_lisp_string(_name: &str, value: &Value) -> Result<LispString, Flow> {
    match value.kind() {
        ValueKind::String => Ok(value
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone()),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

/// Build a file-name `LispString` from raw bytes, preserving raw file-name
/// bytes exactly. ASCII-only names stay unibyte; anything else is treated as
/// Emacs-internal multibyte so eight-bit file-name bytes round-trip faithfully.
fn file_name_lisp_from_bytes(bytes: Vec<u8>) -> LispString {
    if bytes.is_ascii() {
        LispString::from_unibyte(bytes)
    } else {
        LispString::from_emacs_bytes(bytes)
    }
}

/// Wrap a file-name `LispString` as a `Value` without any storage round-trip.
fn file_name_value(name: LispString) -> Value {
    Value::heap_string(name)
}

/// Ensure a directory file-name `LispString` ends with '/', preserving raw
/// file-name bytes (GNU `file-name-as-directory`).
fn ensure_trailing_slash_lisp(dir: &LispString) -> LispString {
    let bytes = dir.as_bytes();
    if bytes.ends_with(b"/") {
        return dir.clone();
    }
    let mut out = bytes.to_vec();
    out.push(b'/');
    file_name_lisp_from_bytes(out)
}

/// Test-only convenience: ensure a directory path `&str` ends with '/'.
#[cfg(test)]
fn ensure_trailing_slash(dir: &str) -> String {
    if dir.ends_with('/') {
        dir.to_string()
    } else {
        format!("{}/", dir)
    }
}

/// Concatenate a directory file-name (already slash-terminated) with an entry
/// name, preserving raw file-name bytes.
fn concat_dir_entry_lisp(dir_with_slash: &LispString, name: &LispString) -> LispString {
    let mut out = Vec::with_capacity(dir_with_slash.as_bytes().len() + name.as_bytes().len());
    out.extend_from_slice(dir_with_slash.as_bytes());
    out.extend_from_slice(name.as_bytes());
    file_name_lisp_from_bytes(out)
}

fn parse_wholenump_count(arg: Option<&Value>) -> Result<Option<usize>, Flow> {
    match arg {
        Some(v) if v.is_fixnum() && v.as_fixnum().unwrap() >= 0 => {
            Ok(Some(v.as_fixnum().unwrap() as usize))
        }
        Some(v) if v.is_fixnum() => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *v],
        )),
        Some(v) if v.is_truthy() => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *v],
        )),
        _ => Ok(None),
    }
}

/// Get UNIX seconds + nanoseconds from SystemTime.
#[cfg(not(unix))]
fn system_time_to_secs_nanos(time: std::time::SystemTime) -> Option<(i64, i64)> {
    let d = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((d.as_secs() as i64, d.subsec_nanos() as i64))
}

#[cfg(unix)]
fn uid_to_name(uid: u32) -> Option<String> {
    neovm_value::system_vocab::posix_lookup::lookup_user_name(uid)
}

#[cfg(unix)]
fn gid_to_name(gid: u32) -> Option<String> {
    neovm_value::system_vocab::posix_lookup::lookup_group_name(gid)
}

// ---------------------------------------------------------------------------
// file-attributes core
// ---------------------------------------------------------------------------

/// Build the Emacs-compatible file-attributes list for a path.
///
/// Returns:
///   (TYPE NLINKS UID GID ATIME MTIME CTIME SIZE MODE GID-CHANGEP INODE DEVICE)
///
/// TYPE is:
///   t        for a directory
///   nil      for a regular file
///   string   for a symlink (the link target)
///
/// Times use the representation selected by `time_output`.
/// If ID-FORMAT is non-nil and not 'integer, UID/GID are returned as strings.
fn build_file_attributes(
    ctx: &mut Context,
    filename: &LispString,
    id_format: FileIdFormat,
    time_output: LispTimeOutput,
    error_filename: &LispString,
) -> Result<Option<Value>, Flow> {
    let path = super::fileio::encode_file_path(ctx, filename)?;
    build_file_attributes_with_metadata(
        ctx,
        &path,
        id_format,
        time_output,
        error_filename,
        |path| fs::symlink_metadata(path),
    )
}

// The metadata operation belongs to this invocation; tests can supply failures
// deterministically without a deletion race or process-wide filesystem hooks.
fn build_file_attributes_with_metadata(
    ctx: &mut Context,
    path: &std::path::Path,
    id_format: FileIdFormat,
    time_output: LispTimeOutput,
    error_filename: &LispString,
    read_metadata: impl FnOnce(&std::path::Path) -> std::io::Result<fs::Metadata>,
) -> Result<Option<Value>, Flow> {
    let sym_meta = match read_metadata(path) {
        Ok(metadata) => metadata,
        // GNU fileio.c:325-335 ignores only absent or inaccessible-by-type
        // metadata; permission, I/O, and symlink-loop failures signal.
        Err(error)
            if matches!(
                Errno::from_io(&error).get(),
                0 | libc::ENOENT | libc::ENOTDIR
            ) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(super::fileio::signal_file_action_error_value(
                error,
                "Getting attributes",
                file_name_value(error_filename.clone()),
            ));
        }
    };

    // Determine file type.
    let file_type = if sym_meta.file_type().is_symlink() {
        match fs::read_link(path) {
            Ok(target) => Value::heap_string(super::fileio::decode_file_name_path(ctx, &target)?),
            Err(error)
                if matches!(
                    Errno::from_io(&error).get(),
                    0 | libc::ENOENT | libc::ENOTDIR | libc::EINVAL
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(super::fileio::signal_file_action_error_value(
                    error,
                    "Reading symbolic link",
                    file_name_value(error_filename.clone()),
                ));
            }
        }
    } else if sym_meta.is_dir() {
        Value::T
    } else {
        Value::NIL
    };

    // GNU (src/dired.c `file_attributes`) performs exactly ONE
    // `emacs_fstatat (..., AT_SYMLINK_NOFOLLOW)` — an lstat — and derives every
    // field from that single result, including the size (`s.st_size`).  For a
    // symlink that means the size is the byte length of the link target string,
    // NOT the resolved target's size.  So never follow the link here: use the
    // lstat metadata (`sym_meta`) for all fields.
    let meta = sym_meta.clone();

    // Number of hard links, inode, and device (lstat semantics: no symlink follow).
    let stat_id = super::fileio::lstat_file_identity(path, &sym_meta);
    let nlinks = u64_to_lisp_integer(stat_id.nlinks);

    // UID / GID. GNU requests accurate Windows security-descriptor ownership
    // specifically for file-attributes (src/dired.c:1070-1080); the platform
    // boundary supplies that without exposing raw SID pointers here.
    // Ask for names only when `id-format' is `string'. Resolving them goes
    // through the name service and dominated every other cost here.
    let ownership = file_identity::for_path(
        path,
        &sym_meta,
        if id_format.ids_as_strings() {
            file_identity::IdentityDetail::WithNames
        } else {
            file_identity::IdentityDetail::IdsOnly
        },
    );
    let (uid_val, gid_val) = if id_format.ids_as_strings() {
        (
            Value::string(
                ownership
                    .user
                    .name
                    .unwrap_or_else(|| ownership.user.id.to_string()),
            ),
            Value::string(
                ownership
                    .group
                    .name
                    .unwrap_or_else(|| ownership.group.id.to_string()),
            ),
        )
    } else {
        (
            Value::fixnum(ownership.user.id),
            Value::fixnum(ownership.group.id),
        )
    };

    // Access time.
    #[cfg(unix)]
    let atime = {
        use std::os::unix::fs::MetadataExt;
        make_lisp_time(sym_meta.atime(), sym_meta.atime_nsec(), time_output)
    };
    #[cfg(not(unix))]
    let atime = meta
        .accessed()
        .ok()
        .and_then(system_time_to_secs_nanos)
        .map(|(secs, nanos)| make_lisp_time(secs, nanos, time_output))
        .unwrap_or(Value::NIL);

    // Modification time.
    #[cfg(unix)]
    let mtime = {
        use std::os::unix::fs::MetadataExt;
        make_lisp_time(meta.mtime(), meta.mtime_nsec(), time_output)
    };
    #[cfg(not(unix))]
    let mtime = meta
        .modified()
        .ok()
        .and_then(system_time_to_secs_nanos)
        .map(|(secs, nanos)| make_lisp_time(secs, nanos, time_output))
        .unwrap_or(Value::NIL);

    // Status change time (ctime on Unix, creation time on other platforms).
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        make_lisp_time(sym_meta.ctime(), sym_meta.ctime_nsec(), time_output)
    };
    #[cfg(not(unix))]
    let ctime = meta
        .created()
        .ok()
        .and_then(system_time_to_secs_nanos)
        .map(|(secs, nanos)| make_lisp_time(secs, nanos, time_output))
        .unwrap_or(Value::NIL);

    // Size.
    let size = Value::fixnum(meta.len() as i64);

    // Mode string (like "drwxr-xr-x").
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        let mode_bits = sym_meta.permissions().mode();
        Value::string(format_mode_string(mode_bits, &sym_meta))
    };
    #[cfg(not(unix))]
    let mode = Value::string(if sym_meta.file_type().is_symlink() {
        // GNU `src/w32.c:5512-5515, 5752-5753`: lstat on a symlink reports
        // `S_IFLNK | 0777` ("lrwxrwxrwx").
        "lrwxrwxrwx"
    } else if meta.is_dir() {
        "drwxr-xr-x"
    } else {
        "-rw-r--r--"
    });

    // GID-CHANGEP: Emacs commonly reports t on Unix filesystems.
    #[cfg(unix)]
    let gid_changep = Value::T;
    #[cfg(not(unix))]
    let gid_changep = Value::NIL;

    // Inode and device.
    let inode = u64_to_lisp_integer(stat_id.inode);
    let device = u64_to_lisp_integer(stat_id.device);

    Ok(Some(Value::list(vec![
        file_type,
        nlinks,
        uid_val,
        gid_val,
        atime,
        mtime,
        ctime,
        size,
        mode,
        gid_changep,
        inode,
        device,
    ])))
}

/// Convert an unsigned stat field (`st_nlink`, `st_ino`, `st_dev`) to a Lisp
/// integer (fixnum fast path, bignum fallback), matching GNU `INT_TO_INTEGER`.
fn u64_to_lisp_integer(val: u64) -> Value {
    match Value::fixnum_from_sign_magnitude(false, val) {
        Some(fixnum) => Value::fixnum(fixnum),
        None => Value::make_integer(malachite::Integer::from(val)),
    }
}

/// Format a Unix file mode string like "drwxr-xr-x", "crw-rw-rw-", or "-rw-r--r--".
#[cfg(unix)]
fn format_mode_string(mode: u32, meta: &fs::Metadata) -> String {
    use std::os::unix::fs::FileTypeExt;

    let mut s = String::with_capacity(10);

    // File type character (gnulib `filemode.c`, used by GNU `src/dired.c`).
    let file_type = meta.file_type();
    s.push(if file_type.is_symlink() {
        'l'
    } else if file_type.is_dir() {
        'd'
    } else if file_type.is_char_device() {
        'c'
    } else if file_type.is_block_device() {
        'b'
    } else if file_type.is_fifo() {
        'p'
    } else if file_type.is_socket() {
        's'
    } else {
        '-'
    });

    // Owner permissions.
    s.push(if mode & 0o400 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o200 != 0 { 'w' } else { '-' });
    s.push(if mode & 0o4000 != 0 {
        if mode & 0o100 != 0 { 's' } else { 'S' }
    } else if mode & 0o100 != 0 {
        'x'
    } else {
        '-'
    });

    // Group permissions.
    s.push(if mode & 0o040 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o020 != 0 { 'w' } else { '-' });
    s.push(if mode & 0o2000 != 0 {
        if mode & 0o010 != 0 { 's' } else { 'S' }
    } else if mode & 0o010 != 0 {
        'x'
    } else {
        '-'
    });

    // Other permissions.
    s.push(if mode & 0o004 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o002 != 0 { 'w' } else { '-' });
    s.push(if mode & 0o1000 != 0 {
        if mode & 0o001 != 0 { 't' } else { 'T' }
    } else if mode & 0o001 != 0 {
        'x'
    } else {
        '-'
    });

    s
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// Context-backed variant of `directory-files-and-attributes`.
/// Expands DIRECTORY through Lisp state before handler dispatch or local I/O.
pub(crate) fn builtin_directory_files_and_attributes(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("directory-files-and-attributes", &args, 1, 6)?;
    expect_lisp_string("directory-files-and-attributes", &args[0])?;
    let dir = match super::fileio::expand_file_operation(
        eval,
        super::fileio::FileOperation::DirectoryFilesAndAttributes,
        &args,
        6,
    )? {
        super::fileio::ExpandedFileOperation::Handled(result) => return Ok(result),
        super::fileio::ExpandedFileOperation::Local { expanded_filename } => {
            expect_lisp_string("directory-files-and-attributes", &expanded_filename)?
        }
    };
    let time_output = super::timefns::lisp_time_output_from_context(eval)?;
    let syntax = super::builtins::search::FastStringMatchSyntax::for_current_buffer(eval);
    directory_files_and_attributes_with_dir(
        eval,
        &args,
        &dir,
        time_output,
        syntax,
        super::fileio::decode_file_name_lisp,
    )
}

#[allow(clippy::too_many_arguments)] // match-time state stays explicit at the GNU-regexp boundary
fn directory_files_and_attributes_with_dir(
    ctx: &mut Context,
    args: &[Value],
    dir: &LispString,
    time_output: LispTimeOutput,
    syntax: super::builtins::search::FastStringMatchSyntax,
    decode_name: impl Fn(&mut Context, &[u8]) -> Result<LispString, Flow>,
) -> EvalResult {
    // GNU dired.c:224-231 validates COUNT and MATCH before opening.
    parse_wholenump_count(args.get(5))?;
    if let Some(pattern) = args.get(2).filter(|value| value.is_truthy()) {
        expect_lisp_string("directory-files-and-attributes", pattern)?;
    }
    let mut names = super::fileio::DirectoryNameSource::open(ctx, dir)?;
    let dir_path = names.directory_path().to_path_buf();
    directory_files_and_attributes_from_reader(
        ctx,
        args,
        dir,
        &dir_path,
        time_output,
        syntax,
        decode_name,
        |ctx| names.next_name(ctx),
        |path| fs::symlink_metadata(path),
    )
}

#[allow(clippy::too_many_arguments)] // GNU's entry processing order stays explicit
fn directory_files_and_attributes_from_reader(
    ctx: &mut Context,
    args: &[Value],
    dir: &LispString,
    dir_path: &std::path::Path,
    time_output: LispTimeOutput,
    syntax: super::builtins::search::FastStringMatchSyntax,
    decode_name: impl Fn(&mut Context, &[u8]) -> Result<LispString, Flow>,
    mut read_name: impl FnMut(&mut Context) -> Result<Option<LispString>, Flow>,
    mut read_metadata: impl FnMut(&std::path::Path) -> std::io::Result<fs::Metadata>,
) -> EvalResult {
    let full_name = args.get(1).is_some_and(|v| v.is_truthy());
    let match_regexp = match args.get(2) {
        Some(v) if v.is_truthy() => Some(expect_lisp_string("directory-files-and-attributes", v)?),
        _ => None,
    };
    let nosort = args.get(3).is_some_and(|v| v.is_truthy());
    // GNU Emacs: return string names unless ID-FORMAT is nil or 'integer.
    let id_format = FileIdFormat::from_id_format_arg(args.get(4));
    let count = parse_wholenump_count(args.get(5))?;

    let root_scope = ctx.save_specpdl_roots();
    let result = (|| {
        let dir_with_slash = ensure_trailing_slash_lisp(dir);
        // (DISPLAY-NAME, FULL-PATH) — both kept byte-faithfully as LispStrings.
        let mut items: VecDeque<(LispString, Value)> = VecDeque::new();
        let mut remaining = count.unwrap_or(usize::MAX);
        while let Some(raw_name) = read_name(ctx)? {
            let name = decode_name(ctx, raw_name.as_bytes())?;
            ctx.maybe_quit()?;
            if let Some(pattern) = match_regexp.as_ref() {
                let matched = syntax
                    .search(
                        ctx.variables(),
                        &ctx.edit.buffers,
                        pattern,
                        &name,
                        super::regex::SearchedString::Owned(name.clone()),
                        0,
                        false,
                    )
                    .map_err(|error| match error {
                        super::builtins::search::FastStringMatchError::Regexp(msg) => signal(
                            LispCondition::InvalidRegexp,
                            vec![Value::string(format!(
                                "Invalid regexp \"{}\": {}",
                                super::emacs_char::to_utf8_lossy(pattern.as_bytes()),
                                msg
                            ))],
                        ),
                        error => error.into_signal(),
                    })?;
                if matched.is_none() {
                    continue;
                }
            }

            let full_path = concat_dir_entry_lisp(&dir_with_slash, &name);
            // GNU looks the entry up by the bytes the directory gave.
            let entry_path = dir_path.join(super::fileio::EncodedOsPath::from_encoded_bytes(
                raw_name.as_bytes(),
            ));
            // GNU dired.c:314-320 fetches metadata before COUNT and skips nil.
            // Error data uses the decoded entry name, not the full display name.
            let Some(attrs) = build_file_attributes_with_metadata(
                ctx,
                &entry_path,
                id_format,
                time_output,
                &name,
                &mut read_metadata,
            )?
            else {
                continue;
            };
            let display_name = if full_name { full_path.clone() } else { name };
            if remaining == 0 {
                break;
            }
            ctx.push_specpdl_root(attrs);
            items.push_front((display_name, attrs));

            if remaining != usize::MAX {
                remaining -= 1;
            }
        }

        let mut items: Vec<(LispString, Value)> = items.into_iter().collect();
        // Sort unless NOSORT is non-nil. Compare byte-faithfully so eight-bit
        // file names order exactly as GNU's string_lessp does.
        if !nosort {
            items.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        }

        // Build result list of (NAME . ATTRIBUTES) cons cells.
        let result: Vec<Value> = items
            .into_iter()
            .map(|(display_name, attrs)| Value::cons(file_name_value(display_name), attrs))
            .collect();

        Ok(Value::list(result))
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

/// Context-backed variant of `file-attributes`.
/// Expands FILENAME and dispatches file-name handlers like GNU `file-attributes`.
pub(crate) fn builtin_file_attributes(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("file-attributes", &args, 1, 2)?;

    // GNU dired.c:Ffile_attributes wraps expand-file-name in an all-error
    // condition handler and returns nil if expansion fails or returns non-string.
    let expanded = match super::fileio::builtin_expand_file_name(eval, &[args[0], Value::NIL]) {
        Ok(value) => value,
        Err(_) => return Ok(Value::NIL),
    };
    let filename_lisp = match expanded.as_lisp_string() {
        Some(string) => string.clone(),
        None => return Ok(Value::NIL),
    };

    let mut handler_args = vec![Value::heap_string(filename_lisp.clone())];
    if args.get(1).is_some_and(|value| value.is_truthy()) {
        handler_args.push(args[1]);
    }
    if let Some(result) =
        super::fileio::dispatch_file_handler(eval, "file-attributes", &handler_args)?
    {
        return Ok(result);
    }

    // GNU Emacs: return string names unless ID-FORMAT is nil or 'integer.
    let id_format = FileIdFormat::from_id_format_arg(args.get(1));
    let time_output = super::timefns::lisp_time_output_from_context(eval)?;

    Ok(
        build_file_attributes(eval, &filename_lisp, id_format, time_output, &filename_lisp)?
            .unwrap_or(Value::NIL),
    )
}

/// (file-attributes-lessp F1 F2)
///
/// Return t if the first element (filename) of F1 is less than that of F2.
/// F1 and F2 are each (NAME . ATTRIBUTES) cons cells as returned by
/// `directory-files-and-attributes`.
pub(crate) fn builtin_file_attributes_lessp(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("file-attributes-lessp", &args, 2, 2)?;

    // GNU (src/dired.c): `return Fstring_lessp (Fcar (f1), Fcar (f2));`.
    // It performs NO type-check on the cars itself — it simply delegates to
    // `string-lessp`, which accepts strings *and* symbols (including `nil`,
    // via SYMBOL_NAME) and only rejects other types.  C argument evaluation
    // order is unspecified, and the compiler that built the reference GNU is
    // observable here: with two bad arguments the signal names whichever
    // `Fcar` ran first (GCC x86-64: the second; Apple Clang: the first).
    use crate::emacs_core::platform_facts::{C_ARGUMENT_EVALUATION, CArgumentEvaluation};
    let (car1, car2) = match C_ARGUMENT_EVALUATION {
        CArgumentEvaluation::RightToLeft => {
            let car2 = file_attributes_lessp_car(&args[1])?;
            let car1 = file_attributes_lessp_car(&args[0])?;
            (car1, car2)
        }
        CArgumentEvaluation::LeftToRight => {
            let car1 = file_attributes_lessp_car(&args[0])?;
            let car2 = file_attributes_lessp_car(&args[1])?;
            (car1, car2)
        }
    };

    super::builtins::builtin_string_lessp_2(eval, car1, car2)
}

/// Take the car of a `file-attributes-lessp` argument with GNU `Fcar`
/// semantics: `nil` yields `nil`, a cons yields its car, and any other type
/// signals `(wrong-type-argument listp ...)`.
fn file_attributes_lessp_car(val: &Value) -> Result<Value, Flow> {
    match val.kind() {
        ValueKind::Nil => Ok(Value::NIL),
        ValueKind::Cons => Ok(val.cons_car()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *val],
        )),
    }
}

/// (system-users)
///
/// Return a list of user names on the system.
/// Reads `/etc/passwd` and returns account names in oracle-compatible order.
pub(crate) fn builtin_system_users(args: &[Value]) -> EvalResult {
    expect_args_range("system-users", &args, 0, 0)?;

    let mut users = read_colon_file_names(&system_users_passwd_path());
    if users.is_empty() {
        let fallback_user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "unknown".to_string());
        users.push(fallback_user);
    }

    Ok(Value::list(
        users.into_iter().map(Value::string).collect::<Vec<_>>(),
    ))
}

/// (system-groups)
///
/// Return a list of group names on the system.
/// Reads `/etc/group` and returns group names in oracle-compatible order.
pub(crate) fn builtin_system_groups(args: &[Value]) -> EvalResult {
    expect_args_range("system-groups", &args, 0, 0)?;
    let groups = read_colon_file_names(&system_groups_path());
    if groups.is_empty() {
        return Ok(Value::NIL);
    }
    Ok(Value::list(
        groups.into_iter().map(Value::string).collect::<Vec<_>>(),
    ))
}

fn parse_colon_file_names(contents: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((name, _rest)) = trimmed.split_once(':') {
            let name = name.trim();
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }
    // Emacs' output order matches reverse file order.
    names.reverse();
    names
}

fn system_users_passwd_path() -> String {
    "/etc/passwd".to_string()
}

fn system_groups_path() -> String {
    "/etc/group".to_string()
}

fn read_colon_file_names(path: &str) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(contents) => parse_colon_file_names(&contents),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Bootstrap variables
// ---------------------------------------------------------------------------

/// Register the variables GNU's `syms_of_dired` (src/dired.c) installs in C.

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "tests/dired_test.rs"]
mod tests;
