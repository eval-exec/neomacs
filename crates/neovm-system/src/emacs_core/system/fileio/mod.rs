//! File I/O primitives for the Elisp VM.
//!
//! Provides path manipulation, file predicates, read/write operations,
//! directory operations, and file attribute queries.

use crate::emacs_core::timefns::{TimestampError, UnixTimestamp};
use neovm_eval::emacs_core::eval::VariableView;
use neovm_value::args::LispArgsExt;
use neovm_value::error::LispCondition;
use neovm_value::error::{expect_args, expect_fixnum, expect_max_args, expect_min_args};
use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::ffi::CString;
// The Apple ACL arms (`native_get_file_acl`) copy `acl_to_text`'s
// NUL-terminated buffer with `CStr::from_ptr`; the import moved out of the
// file when fileio was extracted, leaving the target_vendor = "apple" code
// without the type on macOS.
#[cfg(target_vendor = "apple")]
use std::ffi::CStr;
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use neovm_edit::buffer::{
    BufferId, CharPos0, EmacsByteLen, EmacsBytePos, EmacsByteRange, LispCharPos1,
    TextPositionAnchor, VisitedFileModtime,
};
use neovm_value::heap_types::LispString;

use neovm_eval::emacs_core::eval::AutoSaveNativeWritePolicy;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::ShutdownPhase;
use neovm_value::error::{EvalResult, Flow, RetainedLispValue, signal};
use neovm_value::intern::WellKnown;
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType, eq_value, list_to_vec};

// The pure file-name expansion and file-coding helpers moved to eval data
// (stage-4 K2 oracleb batch 4); the names the remaining system callers use
// resolve through these re-exports.
pub use neovm_eval::emacs_core::eval::data::file_coding::{
    WriteCodingFallback, coding_system_value_to_name, coding_system_value_to_symbol,
    decode_file_name_lisp, resolve_write_coding_system_symbol,
};
pub(crate) use neovm_eval::emacs_core::eval::data::file_name_expand::expand_file_name_lisp_with_home;
use neovm_eval::emacs_core::eval::data::file_name_expand::home_directory_from_process_environment;
#[doc(hidden)]
pub use neovm_eval::emacs_core::eval::data::file_name_expand::{
    default_directory_lisp_in_state, expand_file_name_lisp, resolve_filename_lisp_for_eval,
    resolve_filename_lisp_in_state,
};
pub use neovm_eval::emacs_core::eval::data::file_name_expand::{
    expand_file_name, file_name_absolute_p,
};
use neovm_eval::emacs_core::eval::data::file_name_expand::{
    expand_file_name_bytes_with_home, fallback_root_default_directory, file_name_lisp_from_bytes,
    lisp_file_name_absolute_system_p,
};
#[cfg(windows)]
use neovm_value::system_vocab::file_names::dostounix_filename_bytes;

#[cfg(unix)]
pub(crate) mod directory_stream;

// ===========================================================================
// Path operations (pure, no evaluator needed)
// ===========================================================================

/// Convert a Lisp file-name string to an OS path at the real filesystem boundary.
///
/// The implementation lives in the edit layer, which owns the value-layer
/// string type this conversion binds; the system layer re-exports it.
pub use neovm_edit::emacs_core::file_name::lisp_file_name_to_path_buf;

use neovm_edit::emacs_core::edit_host::EditHost;
#[cfg(any(test, feature = "test-support"))]
pub use neovm_value::system_vocab::file_names::substitute_in_file_name;
use neovm_value::system_vocab::file_names::{
    embedded_absfilename_start, trim_embedded_absfilename_bytes,
};
pub use neovm_value::system_vocab::file_names::{
    file_name_absolute_bytes_p, host_path_to_lisp_file_name_string, path_to_lisp_file_name,
    substitute_in_file_name_lisp,
};

fn canonicalize_with_missing_suffix(path: &Path) -> PathBuf {
    if let Ok(canon) = neovm_value::system_vocab::host_path::canonicalize_host_path(path) {
        return canon;
    }

    let mut prefix = path.to_path_buf();
    let mut suffix = VecDeque::new();
    loop {
        if let Ok(canon_prefix) =
            neovm_value::system_vocab::host_path::canonicalize_host_path(&prefix)
        {
            let mut resolved = canon_prefix;
            for part in suffix {
                resolved.push(part);
            }
            return resolved;
        }

        let Some(name) = prefix.file_name().map(|s| s.to_os_string()) else {
            break;
        };
        suffix.push_front(name);
        if !prefix.pop() {
            break;
        }
    }

    path.to_path_buf()
}

/// Resolve FILENAME to a true name, preserving trailing slash marker semantics.
pub fn file_truename(filename: &str, default_dir: Option<&str>) -> String {
    let expanded = expand_file_name(filename, default_dir);
    let preserve_trailing_slash = expanded.ends_with('/');
    let mut resolved =
        host_path_to_lisp_file_name_string(&canonicalize_with_missing_suffix(Path::new(&expanded)));

    if preserve_trailing_slash && resolved != "/" && !resolved.ends_with('/') {
        resolved.push('/');
    }

    resolved
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn file_truename_lisp_inner(
    filename: &neovm_value::heap_types::LispString,
    default_dir: &neovm_value::heap_types::LispString,
    remaining_links: &mut i64,
    prev_dirs: &mut HashMap<Vec<u8>, neovm_value::heap_types::LispString>,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let filename = lisp_file_name_normalize_directory_separators(filename);
    let default_dir = lisp_file_name_normalize_directory_separators(default_dir);
    let mut filename = if lisp_file_name_absolute_system_p(&filename) {
        filename
    } else {
        expand_file_name_lisp(&filename, Some(&default_dir))
    };

    loop {
        *remaining_links -= 1;
        if *remaining_links < 0 {
            return Err(signal(
                "error",
                vec![Value::string(format!(
                    "Apparent cycle of symbolic links for {}",
                    neovm_value::emacs_char::to_utf8_lossy(filename.as_bytes())
                ))],
            ));
        }

        let mut dir = lisp_file_name_directory(&filename).unwrap_or_else(|| default_dir.clone());
        let dirfile = lisp_directory_file_name(&dir);
        if !lisp_string_runtime_eq(&dir, &dirfile) {
            let dir_key = dir.as_bytes().to_vec();
            if let Some(cached) = prev_dirs.get(&dir_key).cloned() {
                dir = cached;
            } else {
                let new = lisp_file_name_as_directory(&file_truename_lisp_inner(
                    &dirfile,
                    &default_dir,
                    remaining_links,
                    prev_dirs,
                )?);
                prev_dirs.insert(dir_key, new.clone());
                dir = new;
            }
        }

        let filename_no_dir = lisp_file_name_nondirectory(&filename);
        if lisp_file_name_is_ascii_text(&filename_no_dir, b"..") {
            let parent = lisp_directory_file_name(&dir);
            return Ok(match lisp_file_name_directory(&parent) {
                Some(parent_dir) => lisp_directory_file_name(&parent_dir),
                None => parent,
            });
        }
        if lisp_file_name_is_ascii_text(&filename_no_dir, b".") {
            return Ok(lisp_directory_file_name(&dir));
        }

        filename = concat_file_name_lisp(&dir, &filename_no_dir);
        match file_symlink_target_lisp(&filename) {
            Some(target) => {
                filename = lisp_files_splice_dirname_file(&dir, &target);
            }
            None => return Ok(filename),
        }
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn file_truename_lisp(
    filename: &neovm_value::heap_types::LispString,
    default_dir: Option<&neovm_value::heap_types::LispString>,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let default_dir = default_dir
        .cloned()
        .unwrap_or_else(fallback_root_default_directory);
    let mut remaining_links = 100;
    let mut prev_dirs = HashMap::new();
    file_truename_lisp_inner(filename, &default_dir, &mut remaining_links, &mut prev_dirs)
}

/// Return the directory part of FILENAME, or None if there is no directory part.
/// Like Emacs `file-name-directory`: includes the trailing slash.
///
/// Test-support adapter over [`lisp_file_name_directory`], the core the
/// `file-name-directory` builtin calls.  It exists so the moved system tests
/// can name a production path cross-crate; it holds no file-name logic of its
/// own (B15-1: the old &str copy was false coverage).
#[cfg(any(test, feature = "test-support"))]
pub fn file_name_directory(filename: &str) -> Option<String> {
    let lisp = file_name_lisp_from_bytes(filename.as_bytes().to_vec(), !filename.is_ascii());
    lisp_file_name_directory(&lisp).map(|dir| String::from_utf8_lossy(dir.as_bytes()).into_owned())
}

/// Return the non-directory part of FILENAME.
/// Like Emacs `file-name-nondirectory`.
///
/// Test-support adapter over the production
/// [`lisp_file_name_nondirectory`] core (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_name_nondirectory(filename: &str) -> String {
    let lisp = file_name_lisp_from_bytes(filename.as_bytes().to_vec(), !filename.is_ascii());
    String::from_utf8_lossy(lisp_file_name_nondirectory(&lisp).as_bytes()).into_owned()
}

/// Return the extension of FILENAME.
/// When PERIOD is nil, returns extension without the leading dot, or nil if missing.
/// Return FILENAME as a directory name (must end in `/`).
/// Like Emacs `file-name-as-directory`.
///
/// Test-support adapter over the production
/// [`lisp_file_name_as_directory`] core (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_name_as_directory(filename: &str) -> String {
    let lisp = file_name_lisp_from_bytes(filename.as_bytes().to_vec(), !filename.is_ascii());
    String::from_utf8_lossy(lisp_file_name_as_directory(&lisp).as_bytes()).into_owned()
}

/// Return directory FILENAME in file-name form (without trailing slash).
/// Like Emacs `directory-file-name`.
pub fn directory_file_name(filename: &str) -> String {
    if filename.is_empty() {
        return String::new();
    }

    // Emacs keeps exactly two leading slashes as a distinct root marker.
    if filename.bytes().all(|b| b == b'/') {
        return if filename.len() == 2 {
            "//".to_string()
        } else {
            "/".to_string()
        };
    }

    filename.trim_end_matches('/').to_string()
}

/// Concatenate file name components with separator insertion between
/// non-empty components, skipping empty components.
/// Like Emacs `file-name-concat` after filtering nil/empty args.
///
/// Test-support adapter over the production [`file_name_concat_lisp`] core
/// (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_name_concat(parts: &[&str]) -> String {
    let lisp_parts: Vec<_> = parts
        .iter()
        .map(|part| file_name_lisp_from_bytes(part.as_bytes().to_vec(), !part.is_ascii()))
        .collect();
    let refs: Vec<_> = lisp_parts.iter().collect();
    String::from_utf8_lossy(file_name_concat_lisp(&refs).as_bytes()).into_owned()
}

/// Return true if NAME is a directory name (ends with a directory separator).
///
/// Test-support adapter over the production `directory-name-p` builtin
/// (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn directory_name_p(name: &str) -> bool {
    matches!(
        builtin_directory_name_p(vec![Value::string(name)]),
        Ok(value) if value.is_truthy()
    )
}

fn file_name_directory_separator_byte(byte: u8) -> bool {
    #[cfg(windows)]
    {
        byte == b'/' || byte == b'\\'
    }
    #[cfg(not(windows))]
    {
        byte == b'/'
    }
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
static DEFAULT_FILE_MODE_MASK: AtomicU32 = AtomicU32::new(0o022);
static DEFAULT_FILE_MODE_MASK_INIT: Once = Once::new();

fn init_default_file_mode_mask() {
    DEFAULT_FILE_MODE_MASK_INIT.call_once(|| {
        #[cfg(unix)]
        unsafe {
            let old = libc::umask(0);
            libc::umask(old);
            DEFAULT_FILE_MODE_MASK.store(old as u32, Ordering::Relaxed);
        }
    });
}

// ===========================================================================
// File predicates (pure)
// ===========================================================================

/// Return true if FILENAME exists (file, directory, symlink, etc.).
pub fn file_exists_p(filename: &str) -> bool {
    Path::new(filename).exists()
}

/// Return true if FILENAME is readable.
#[cfg(any(test, feature = "test-support"))]
pub fn file_readable_p(filename: &str) -> bool {
    file_readable_path(Path::new(filename))
}

/// Return true if FILENAME is currently locked by Emacs lockfiles.
///
/// NeoVM currently does not implement lockfile probing, so this returns nil.
pub(crate) fn file_locked_p(_filename: &neovm_value::heap_types::LispString) -> bool {
    false
}

/// Return filesystem capacity information for PATH.
///
/// The tuple layout matches Emacs `file-system-info`:
/// `(TOTAL-BYTES FREE-BYTES AVAILABLE-BYTES)`.
fn file_system_info_path(path: &Path) -> std::io::Result<(i64, i64, i64)> {
    #[cfg(unix)]
    {
        fn saturating_i64(v: u128) -> i64 {
            if v > i64::MAX as u128 {
                i64::MAX
            } else {
                v as i64
            }
        }

        let c_path = path_to_cstring(path).map_err(|_| {
            std::io::Error::new(ErrorKind::InvalidInput, "embedded NUL in file name")
        })?;
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stats as *mut libc::statvfs) } != 0 {
            return Err(std::io::Error::last_os_error());
        }

        let block_size = if stats.f_frsize > 0 {
            stats.f_frsize as u128
        } else {
            stats.f_bsize as u128
        };
        let total = (stats.f_blocks as u128) * block_size;
        let free = (stats.f_bfree as u128) * block_size;
        let available = (stats.f_bavail as u128) * block_size;
        Ok((
            saturating_i64(total),
            saturating_i64(free),
            saturating_i64(available),
        ))
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok((0, 0, 0))
    }
}

/// Return true if FILENAME is a directory.
///
/// Test-support adapter over the production [`file_directory_path`] core the
/// `file-directory-p` builtin calls (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_directory_p(filename: &str) -> bool {
    file_directory_path(Path::new(filename))
}

/// Return true if FILENAME is a regular file.
///
/// Test-support adapter over the production [`file_regular_path`] core the
/// `file-regular-p` builtin calls (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_regular_p(filename: &str) -> bool {
    file_regular_path(Path::new(filename))
}

/// Return true if FILENAME is a symbolic link.
/// Return true if FILENAME is a symbolic link. Used by predicates that
/// only need a yes/no answer (e.g. internal helpers); the public
/// `file-symlink-p` builtin returns the link target instead.
///
/// Test-support adapter over the production [`file_symlink_target_lisp`]
/// core the `file-symlink-p` builtin calls (B15-1: no duplicated logic).
#[cfg(any(test, feature = "test-support"))]
pub fn file_symlink_p(filename: &str) -> bool {
    let lisp = file_name_lisp_from_bytes(filename.as_bytes().to_vec(), !filename.is_ascii());
    file_symlink_target_lisp(&lisp).is_some()
}

pub(crate) fn file_symlink_target_lisp(
    filename: &neovm_value::heap_types::LispString,
) -> Option<neovm_value::heap_types::LispString> {
    let path = lisp_file_name_to_path_buf(filename);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    fs::read_link(&path)
        .ok()
        .map(|target| path_to_lisp_file_name(&target))
}

fn file_newer_than_file_path(file1: &Path, file2: &Path) -> bool {
    let meta1 = match fs::metadata(file1) {
        Ok(meta) => meta,
        Err(_) => return false,
    };
    let meta2 = match fs::metadata(file2) {
        Ok(meta) => meta,
        Err(_) => return true,
    };

    let mtime1 = match meta1.modified() {
        Ok(time) => time,
        Err(_) => return false,
    };
    let mtime2 = match meta2.modified() {
        Ok(time) => time,
        Err(_) => return true,
    };
    mtime1 > mtime2
}

// ===========================================================================
// File I/O operations
// ===========================================================================

/// Write CONTENT to FILENAME, optionally appending.
///
/// Test-support adapter over the production opening/writing core
/// [`write_bytes_to_file_with_mode`] that `write-region` uses (`write_region`
/// calls it with its encoded bytes); the helper only skips the coding step,
/// so it is not a parallel writer implementation (B15-1).
#[cfg(any(test, feature = "test-support"))]
pub fn write_string_to_file(content: &str, filename: &str, append: bool) -> std::io::Result<()> {
    let mode = if append {
        FileWriteMode::Append
    } else {
        FileWriteMode::Truncate
    };
    let file = write_bytes_to_file_with_mode(
        content.as_bytes(),
        Path::new(filename),
        mode,
        DEFAULT_FILE_CREATION_MODE,
    )?;
    drop(file);
    Ok(())
}

#[derive(Clone, Copy)]
enum FileWriteMode {
    Truncate,
    Append,
    Seek(u64),
    /// `O_WRONLY | O_CREAT | O_EXCL` — used by `write-region` when MUSTBENEW is
    /// `excl`.  Fails with `ErrorKind::AlreadyExists` (EEXIST) if the file
    /// already exists, matching GNU's `open_flags |= O_EXCL`.
    Excl,
}

/// The three meanings GNU assigns to `write-region`'s VISIT argument.
///
/// GNU always retains a `visit_file` for locking and completion messages, but
/// only `t` and strings make the current buffer visit that file.  A different
/// non-nil value requests a quiet, non-visiting write.  Keeping those states
/// distinct prevents the reporting path from being accidentally coupled to
/// the buffer-visiting path.
enum WriteRegionVisit {
    ReportOnly(Value),
    Visit(Value),
    Quiet(Value),
}

impl WriteRegionVisit {
    fn from_lisp(eval: &mut Context, argument: Value, output_file: Value) -> Result<Self, Flow> {
        Ok(if argument.is_t() {
            Self::Visit(output_file)
        } else if argument.is_string() {
            // Keep the actual canonical result, including its identity, for
            // the default lock name and visiting-state completion.
            let expanded = builtin_expand_file_name(eval, vec![argument, Value::NIL])?;
            eval.push_specpdl_root(expanded);
            let _ = eval.expect_lisp_string(expanded)?;
            Self::Visit(expanded)
        } else if argument.is_nil() {
            Self::ReportOnly(output_file)
        } else {
            Self::Quiet(output_file)
        })
    }

    pub fn file_name(&self) -> Value {
        match self {
            Self::ReportOnly(file) | Self::Visit(file) | Self::Quiet(file) => *file,
        }
    }

    fn visited_file(&self) -> Option<Value> {
        match self {
            Self::Visit(file) => Some(*file),
            Self::ReportOnly(_) | Self::Quiet(_) => None,
        }
    }

    fn reports_completion(&self) -> bool {
        match self {
            Self::ReportOnly(_) | Self::Visit(_) => true,
            Self::Quiet(_) => false,
        }
    }
}

#[derive(Clone, Copy)]
enum WriteRegionCompletion {
    Wrote,
    AddedTo,
    Updated,
}

impl WriteRegionCompletion {
    fn from_append_argument(append: Value) -> Self {
        if append.is_number() {
            Self::Updated
        } else if append.is_truthy() {
            Self::AddedTo
        } else {
            Self::Wrote
        }
    }

    fn message_format(self) -> &'static str {
        match self {
            Self::Wrote => "Wrote %s",
            Self::AddedTo => "Added to %s",
            Self::Updated => "Updated %s",
        }
    }
}

/// The permission bits GNU `write_region` passes to open(2) for an ordinary
/// write (`mode = auto_saving ? auto_save_mode_bits : 0666`,
/// src/fileio.c:5645).  The process umask still applies.
const DEFAULT_FILE_CREATION_MODE: u32 = 0o666;

/// Write raw bytes to a file, returning the open `File` handle so the caller
/// can optionally `sync_all()` before the handle is dropped.
///
/// CREATION_MODE is the permission argument of open(2): the umask masks it,
/// and it only matters when this write creates the file, since an existing
/// file keeps its modes.  GNU's MS-DOS/Windows build ignores the computed
/// bits (`mode = S_IREAD | S_IWRITE`, src/fileio.c:5642-5646), which is the
/// platform default there.

fn write_bytes_to_file_with_mode(
    content: &[u8],
    filename: &Path,
    mode: FileWriteMode,
    creation_mode: u32,
) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(creation_mode);
    }
    #[cfg(not(unix))]
    let _ = creation_mode;
    match mode {
        FileWriteMode::Truncate => {
            options.create(true).truncate(true);
        }
        FileWriteMode::Append => {
            options.create(true).append(true);
        }
        FileWriteMode::Seek(_) => {
            options.create(true);
        }
        FileWriteMode::Excl => {
            // `create_new` maps to O_CREAT | O_EXCL.
            options.create_new(true);
        }
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    let mut file = options.open(filename)?;
    if let FileWriteMode::Seek(offset) = mode {
        file.seek(SeekFrom::Start(offset))?;
    }
    file.write_all(content)?;
    Ok(file)
}

// ===========================================================================
// Directory operations
// ===========================================================================

#[cfg(not(unix))]
fn read_directory_names_lisp(
    dir: &neovm_value::heap_types::LispString,
) -> Result<Vec<neovm_value::heap_types::LispString>, DirectoryFilesError> {
    let entries =
        fs::read_dir(lisp_file_name_to_path_buf(dir)).map_err(|e| DirectoryFilesError::Io {
            action: "Opening directory",
            err: e,
        })?;
    let mut names = vec![
        neovm_value::heap_types::LispString::from_unibyte(b".".to_vec()),
        neovm_value::heap_types::LispString::from_unibyte(b"..".to_vec()),
    ];
    for entry in entries {
        let entry = entry.map_err(|e| DirectoryFilesError::Io {
            action: "Reading directory entry",
            err: e,
        })?;
        // Keep the host entry bytes intact here.  Public directory primitives
        // apply GNU's DECODE_FILE step before matching or returning names.
        names.push(path_to_lisp_file_name(Path::new(&entry.file_name())));
    }
    Ok(names)
}

/// A directory scan owns its stream and filename for this invocation only.
/// Unix keeps native dot positions; other platforms preserve their host reader.
#[doc(hidden)]
pub struct DirectoryNameSource {
    directory: LispString,
    #[cfg(unix)]
    stream: directory_stream::DirectoryStream,
    #[cfg(not(unix))]
    names: std::vec::IntoIter<LispString>,
}
impl DirectoryNameSource {
    pub fn open(directory: &LispString) -> Result<Self, Flow> {
        #[cfg(unix)]
        let stream =
            directory_stream::DirectoryStream::open(&lisp_file_name_to_path_buf(directory))
                .map_err(|error| {
                    let (action, err) = error.into_parts();
                    signal_file_action_error_value(
                        err,
                        action,
                        Value::heap_string(directory.clone()),
                    )
                })?;
        #[cfg(not(unix))]
        let names = read_directory_names_lisp(directory)
            .map_err(|err| signal_directory_files_error(err, directory))?
            .into_iter();
        Ok(Self {
            directory: directory.clone(),
            #[cfg(unix)]
            stream,
            #[cfg(not(unix))]
            names,
        })
    }
    pub fn next_name(&mut self, ctx: &mut Context) -> Result<Option<LispString>, Flow> {
        #[cfg(unix)]
        {
            self.stream
                .next_name(|| ctx.maybe_quit())
                .map_err(|err| match err {
                    directory_stream::DirectoryNextError::Quit(flow) => flow,
                    directory_stream::DirectoryNextError::Io(err) => {
                        signal_file_action_error_value(
                            err,
                            "Reading directory",
                            Value::heap_string(self.directory.clone()),
                        )
                    }
                })
        }
        #[cfg(not(unix))]
        {
            Ok(self.names.next())
        }
    }
}

#[derive(Debug)]
enum DirectoryFilesError {
    Flow(Flow),
    #[cfg(not(unix))]
    Io {
        action: &'static str,
        err: std::io::Error,
    },
    InvalidRegexp(String),
    MatchSyntax(neovm_eval::emacs_core::builtins::search::FastStringMatchError),
}

/// Test-support surface for the re-homed core fileio tests.
///
/// These wrap private implementation detail the tests exercise directly:
/// the decoder result is mirrored with public fields because the production
/// type is private to this module (TEST-SUPPORT-DESIGN rule 8; no product
/// visibility change).
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use neovm_eval::emacs_core::eval::Context;
    use neovm_value::error::Flow;
    use neovm_value::heap_types::LispString;
    use neovm_value::intern::{intern, resolve_sym};

    /// Public mirror of the private `DecodedFileContents`.
    pub struct DecodedFileContentsForTest {
        pub text: LispString,
        pub coding: String,
    }

    impl DecodedFileContentsForTest {
        pub fn text(&self) -> &LispString {
            &self.text
        }
    }

    pub fn decode_insert_file_contents_for_test(
        eval: &mut Context,
        bytes: &[u8],
        multibyte: bool,
        coding_system_for_read: Option<&str>,
    ) -> Result<DecodedFileContentsForTest, Flow> {
        super::decode_insert_file_contents(
            eval,
            bytes,
            multibyte,
            coding_system_for_read
                .filter(|name| !name.is_empty())
                .map(intern),
            neovm_text::encoding::FileDecodeTarget::Text,
        )
        .map(|decoded| match decoded {
            neovm_text::encoding::DecodedFileBytes::Text {
                text,
                coding_system,
                ..
            } => DecodedFileContentsForTest {
                text,
                coding: resolve_sym(coding_system).to_owned(),
            },
            neovm_text::encoding::DecodedFileBytes::AlreadyInserted { .. } => {
                unreachable!("text-only test facade does not select a gap destination")
            }
        })
    }
}

/// Test-support entry for the re-homed core fileio tests: the caller owns
/// the evaluator, so this crate keeps no upward boot edge.  The private
/// `DirectoryFilesError` is flattened to its debug form because the moved
/// tests only assert success.
#[cfg(any(test, feature = "test-support"))]
pub fn directory_files_for_test(
    eval: &mut Context,
    dir: &neovm_value::heap_types::LispString,
    full: bool,
    match_regex: Option<&neovm_value::heap_types::LispString>,
    nosort: bool,
    count: Option<usize>,
) -> Result<Vec<neovm_value::heap_types::LispString>, String> {
    let syntax =
        neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax::for_current_buffer(eval);
    directory_files_with_decoder(
        eval,
        dir,
        full,
        match_regex,
        nosort,
        count,
        syntax,
        |_, bytes| neovm_value::heap_types::LispString::from_unibyte(bytes.to_vec()),
    )
    .map_err(|error| format!("{error:?}"))
}

#[allow(clippy::too_many_arguments)] // match-time state stays explicit at the GNU-regexp boundary
fn directory_files_with_decoder(
    ctx: &mut Context,
    dir: &neovm_value::heap_types::LispString,
    full: bool,
    match_regex: Option<&neovm_value::heap_types::LispString>,
    nosort: bool,
    count: Option<usize>,
    syntax: neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax,
    decode_name: impl Fn(&Context, &[u8]) -> neovm_value::heap_types::LispString,
) -> Result<Vec<neovm_value::heap_types::LispString>, DirectoryFilesError> {
    let mut names = DirectoryNameSource::open(dir).map_err(DirectoryFilesError::Flow)?;

    // Emacs builds this list via `cons` while scanning readdir output.
    // That makes NOSORT results reverse the traversal order and applies COUNT
    // before sort.
    let mut result = VecDeque::new();
    let mut remaining = count.unwrap_or(usize::MAX);
    let dir_with_slash = lisp_file_name_as_directory(dir);

    while let Some(raw_name) = names.next_name(ctx).map_err(DirectoryFilesError::Flow)? {
        let name = decode_name(ctx, raw_name.as_bytes());
        ctx.maybe_quit().map_err(DirectoryFilesError::Flow)?;
        if let Some(pattern) = match_regex {
            let matched = syntax
                .search(
                    ctx.variables(),
                    &ctx.edit.buffers,
                    pattern,
                    &name,
                    neovm_text::emacs_core::regex::SearchedString::Owned(name.clone()),
                    0,
                    false,
                )
                .map_err(|error| match error {
                    neovm_eval::emacs_core::builtins::search::FastStringMatchError::Regexp(msg) => {
                        DirectoryFilesError::InvalidRegexp(format!(
                            "Invalid regexp \"{}\": {}",
                            neovm_value::emacs_char::to_utf8_lossy(pattern.as_bytes()),
                            msg
                        ))
                    }
                    error => DirectoryFilesError::MatchSyntax(error),
                })?;
            if matched.is_none() {
                continue;
            }
        }

        // GNU dired.c:248 opens first and checks COUNT after matching (351).
        if remaining == 0 {
            break;
        }
        if full {
            result.push_front(concat_file_name_lisp(&dir_with_slash, &name));
        } else {
            result.push_front(name);
        }

        if remaining != usize::MAX {
            remaining -= 1;
        }
    }

    let mut result: Vec<neovm_value::heap_types::LispString> = result.into_iter().collect();
    if !nosort {
        result.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    }
    Ok(result)
}

// ===========================================================================
// File management
// ===========================================================================

/// Delete FILENAME.
#[cfg(any(test, feature = "test-support"))]
pub fn delete_file(filename: &str) -> std::io::Result<()> {
    unlink_file_path(Path::new(filename))
}

/// The portable entry point for Emacs `unlink' semantics.
///
/// Windows needs an explicit policy boundary because Rust's standard-library
/// deletion intentionally bypasses the read-only attribute, whereas GNU
/// clears that attribute first and exposes the change to file notifications.
#[doc(hidden)]
pub fn unlink_file_path(path: &Path) -> std::io::Result<()> {
    std::cfg_select! {
        windows => crate::emacs_core::w32::filesystem::unlink(path),
        _ => fs::remove_file(path),
    }
}

/// Rename file FROM to TO.
#[cfg(any(test, feature = "test-support"))]

pub fn rename_file(from: &str, to: &str) -> std::io::Result<()> {
    rename_path_with_cross_device_fallback(Path::new(from), Path::new(to), true, |from, to| {
        #[expect(
            clippy::disallowed_methods,
            reason = "Elisp rename-file helper used by tests. This is a user-level move, not artifact publication."
        )]
        fs::rename(from, to)
    })
}

fn is_cross_device_rename_error(err: &std::io::Error) -> bool {
    crate::emacs_core::errno::Errno::from_io(err).get() == libc::EXDEV
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn rename_path_with_cross_device_fallback<F>(
    from_path: &Path,
    to_path: &Path,
    ok_if_exists: bool,
    rename: F,
) -> std::io::Result<()>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    match rename(from_path, to_path) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device_rename_error(&err) => {
            rename_regular_file_by_copy_delete(from_path, to_path, ok_if_exists)
        }
        Err(err) => Err(err),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]

fn rename_regular_file_by_copy_delete(
    from_path: &Path,
    to_path: &Path,
    ok_if_exists: bool,
) -> std::io::Result<()> {
    let from_meta = fs::symlink_metadata(from_path)?;

    if fs::symlink_metadata(to_path).is_ok() && !ok_if_exists {
        return Err(std::io::Error::from(ErrorKind::AlreadyExists));
    }

    // GNU `Frename_file`'s EXDEV fallback (fileio.c) honors the source type:
    // a directory is `copy-directory`'d then `delete-directory`'d, a symlink is
    // recreated, a regular file is `copy-file`'d. Mirror that so a
    // cross-filesystem move — e.g. magit trashing an untracked directory to
    // ~/.local/share/Trash (#189) — succeeds instead of re-raising EXDEV.
    let from_type = from_meta.file_type();
    if from_type.is_symlink() {
        copy_symlink(from_path, to_path)?;
        fs::remove_file(from_path)
    } else if from_type.is_dir() {
        copy_dir_recursive(from_path, to_path)?;
        fs::remove_dir_all(from_path)
    } else {
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
        )]
        fs::copy(from_path, to_path)?;
        fs::set_permissions(to_path, from_meta.permissions())?;
        fs::remove_file(from_path)
    }
}

/// Recreate the symlink at `to_path` pointing at the same target as the symlink
/// at `from_path` (for the cross-device rename fallback).
fn copy_symlink(from_path: &Path, to_path: &Path) -> std::io::Result<()> {
    let target = fs::read_link(from_path)?;
    if fs::symlink_metadata(to_path).is_ok() {
        let _ = fs::remove_file(to_path).or_else(|_| fs::remove_dir_all(to_path));
    }
    #[cfg(unix)]
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
        )]
        std::os::unix::fs::symlink(&target, to_path)
    }
    #[cfg(windows)]
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU file or process primitive: creates the user-named symbolic link with GNU semantics; not the artifact seam."
        )]
        let link = if fs::metadata(from_path).map(|m| m.is_dir()).unwrap_or(false) {
            std::os::windows::fs::symlink_dir(&target, to_path)
        } else {
            std::os::windows::fs::symlink_file(&target, to_path)
        };
        link
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = target;
        Err(std::io::Error::from(ErrorKind::Unsupported))
    }
}

/// Recursively copy directory `from` to `to`, preserving directory permissions,
/// recreating symlinks, and copying regular files — the cross-device rename
/// fallback's stand-in for GNU's `copy-directory`.

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    if let Ok(meta) = fs::metadata(from) {
        let _ = fs::set_permissions(to, meta.permissions());
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            copy_symlink(&src, &dst)?;
        } else if file_type.is_dir() {
            copy_dir_recursive(&src, &dst)?;
        } else {
            #[expect(
                clippy::disallowed_methods,
                reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
            )]
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Copy file FROM to TO.

pub fn copy_file(from: &str, to: &str) -> std::io::Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    fs::copy(from, to).map(|_| ())
}

// ===========================================================================
// File attributes
// ===========================================================================

/// Metadata about a file.
#[derive(Debug, Clone)]
pub struct FileAttributes {
    pub size: u64,
    pub nlinks: u64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub modified: Option<f64>, // seconds since epoch
    pub modes: u32,
}

/// Platform-neutral lstat identity fields (`st_nlink`, `st_ino`, `st_dev`)
/// for `file-attributes` (GNU `src/dired.c` + `src/w32.c:5427-5481, 5726-5735`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LstatFileIdentity {
    pub nlinks: u64,
    pub inode: u64,
    pub device: u64,
}

/// Query lstat identity (`nlinks`, `inode`, `device`) without following symlinks.
pub fn lstat_file_identity(path: &Path, sym_meta: &fs::Metadata) -> LstatFileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        LstatFileIdentity {
            nlinks: sym_meta.nlink(),
            inode: sym_meta.ino(),
            device: sym_meta.dev(),
        }
    }
    #[cfg(windows)]
    {
        let _ = sym_meta;
        crate::emacs_core::w32::filesystem::lstat_identity(path)
            .map(|id| LstatFileIdentity {
                nlinks: id.nlinks,
                inode: id.inode,
                device: id.device,
            })
            .unwrap_or(LstatFileIdentity {
                nlinks: 1,
                inode: 0,
                device: 0,
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, sym_meta);
        LstatFileIdentity {
            nlinks: 1,
            inode: 0,
            device: 0,
        }
    }
}

/// Return file attributes for FILENAME, or None if the file doesn't exist.
pub fn file_attributes(filename: &str) -> Option<FileAttributes> {
    let meta = fs::metadata(filename).ok()?;
    let symlink_meta = fs::symlink_metadata(filename).ok();

    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64());

    #[cfg(unix)]
    let modes = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    };
    #[cfg(not(unix))]
    let modes = if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    };

    #[cfg(unix)]
    let nlinks = {
        use std::os::unix::fs::MetadataExt;
        meta.nlink()
    };
    #[cfg(not(unix))]
    let nlinks = 1;

    Some(FileAttributes {
        size: meta.len(),
        nlinks,
        is_dir: meta.is_dir(),
        is_symlink: symlink_meta.is_some_and(|m| m.file_type().is_symlink()),
        modified,
        modes,
    })
}

// ===========================================================================
// Builtin wrappers — pure (no evaluator needed)
// ===========================================================================

fn expect_lisp_string_strict(value: &Value) -> Result<neovm_value::heap_types::LispString, Flow> {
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

fn expect_lisp_filename_string_strict(
    value: &Value,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let string = expect_lisp_string_strict(value)?;
    if string.as_bytes().contains(&0) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("filenamep"), *value],
        ));
    }
    Ok(string)
}

fn empty_file_name_lisp_string() -> neovm_value::heap_types::LispString {
    neovm_value::heap_types::LispString::from_unibyte(Vec::new())
}

fn invalid_file_name_handler_result() -> Flow {
    signal(
        "error",
        vec![Value::string(
            "Invalid handler in ‘file-name-handler-alist’",
        )],
    )
}

fn file_name_handler_string_or_nil(result: Value) -> Value {
    if result.is_string() {
        result
    } else {
        Value::NIL
    }
}

fn file_name_handler_string_or_error(result: Value) -> EvalResult {
    if result.is_string() {
        Ok(result)
    } else {
        Err(invalid_file_name_handler_result())
    }
}

fn file_name_concat_result_multibyte(parts: &[&neovm_value::heap_types::LispString]) -> bool {
    let any_multibyte = parts.iter().any(|part| part.is_multibyte());
    let any_unibyte_non_ascii = parts
        .iter()
        .any(|part| !part.is_multibyte() && !part.is_ascii());
    any_multibyte && !any_unibyte_non_ascii
}

fn concat_file_name_lisp(
    left: &neovm_value::heap_types::LispString,
    right: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    let mut bytes = Vec::with_capacity(left.as_bytes().len() + right.as_bytes().len());
    bytes.extend_from_slice(left.as_bytes());
    bytes.extend_from_slice(right.as_bytes());
    file_name_lisp_from_bytes(bytes, file_name_concat_result_multibyte(&[left, right]))
}

/// `file-name-concat` over Lisp file names, preserving raw file-name bytes
/// (skips empty components and inserts `/` separators, like the &str
/// `file_name_concat` but without the storage-String round-trip).
fn file_name_concat_lisp(
    parts: &[&neovm_value::heap_types::LispString],
) -> neovm_value::heap_types::LispString {
    let non_empty: Vec<&neovm_value::heap_types::LispString> = parts
        .iter()
        .copied()
        .filter(|part| !part.as_bytes().is_empty())
        .collect();
    let Some((first, rest)) = non_empty.split_first() else {
        return empty_file_name_lisp_string();
    };
    let mut out = first.as_bytes().to_vec();
    for part in rest {
        if out.last() != Some(&b'/') {
            out.push(b'/');
        }
        out.extend_from_slice(part.as_bytes());
    }
    file_name_lisp_from_bytes(out, file_name_concat_result_multibyte(&non_empty))
}

fn lisp_file_name_directory(
    filename: &neovm_value::heap_types::LispString,
) -> Option<neovm_value::heap_types::LispString> {
    let bytes = filename.as_bytes();
    if bytes
        .last()
        .is_some_and(|&byte| file_name_directory_separator_byte(byte))
    {
        return (!bytes.is_empty())
            .then(|| lisp_file_name_normalize_directory_separators(filename));
    }
    if let Some(pos) = bytes
        .iter()
        .rposition(|&byte| file_name_directory_separator_byte(byte))
    {
        return Some(lisp_file_name_normalize_directory_separators(
            &file_name_lisp_from_bytes(bytes[..=pos].to_vec(), filename.is_multibyte()),
        ));
    }
    // GNU `file_name_directory` (fileio.c) treats the drive `:` as a directory
    // boundary under DOS_NT: the directory of a drive-relative name (`c:` or
    // `c:foo`, with no slash) is the drive `c:`, so it never returns nil for one.
    // Without this, walking such a path up to the bare drive -- e.g.
    // `org-persist--check-write-access`'s parent loop -- evaluates
    // `(directory-file-name (file-name-directory "c:"))` and signals
    // `wrong-type-argument stringp,nil`, which broke byte-compiling org on
    // Windows.  Mirrors the windows drive branch already in
    // `lisp_directory_file_name`.
    #[cfg(windows)]
    if matches!(bytes, [drive, b':', ..] if drive.is_ascii_alphabetic()) {
        let mut drive_bytes = bytes[..2].to_vec();
        dostounix_filename_bytes(&mut drive_bytes);
        return Some(file_name_lisp_from_bytes(
            drive_bytes,
            filename.is_multibyte(),
        ));
    }
    None
}

#[cfg(windows)]
fn lisp_file_name_normalize_directory_separators(
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    // GNU's Ffile_name_directory always builds a fresh string
    // (`make_specified_string`) and runs `dostounix_filename` under DOS_NT
    // (src/fileio.c:480-500), so text properties never leak and both drive
    // letter casing and separators are normalized.
    let mut bytes = filename.as_bytes().to_vec();
    dostounix_filename_bytes(&mut bytes);
    file_name_lisp_from_bytes(bytes, filename.is_multibyte())
}

#[cfg(not(windows))]
fn lisp_file_name_normalize_directory_separators(
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    // Ffile_name_directory allocates (`make_specified_string`); do not leak
    // the input's text properties through a clone.
    file_name_lisp_from_bytes(filename.as_bytes().to_vec(), filename.is_multibyte())
}

fn lisp_file_name_nondirectory(
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    let bytes = filename.as_bytes();
    if bytes
        .last()
        .is_some_and(|&byte| file_name_directory_separator_byte(byte))
    {
        return file_name_lisp_from_bytes(Vec::new(), filename.is_multibyte());
    }
    match bytes
        .iter()
        .rposition(|&byte| file_name_directory_separator_byte(byte))
    {
        Some(pos) => file_name_lisp_from_bytes(bytes[pos + 1..].to_vec(), filename.is_multibyte()),
        // GNU's Ffile_name_nondirectory returns `make_specified_string`,
        // a fresh property-free string even when there is no separator.
        // `filename.clone()` would carry the input's text properties (the
        // company-c-headers `directory` property leak).
        None => file_name_lisp_from_bytes(bytes.to_vec(), filename.is_multibyte()),
    }
}

fn lisp_file_name_as_directory(
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    if filename.as_bytes().is_empty() {
        return file_name_lisp_from_bytes(b"./".to_vec(), filename.is_multibyte());
    }
    // GNU `file_name_as_directory` (src/fileio.c:612-632): append `/` unless
    // the last byte is already `IS_DIRECTORY_SEP`, then run
    // `dostounix_filename` under DOS_NT. Always allocates a fresh string so
    // input text properties do not reach the result.
    let mut bytes = filename.as_bytes().to_vec();
    if !bytes
        .last()
        .is_some_and(|&byte| file_name_directory_separator_byte(byte))
    {
        bytes.push(b'/');
    }
    #[cfg(windows)]
    dostounix_filename_bytes(&mut bytes);
    file_name_lisp_from_bytes(bytes, filename.is_multibyte())
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn lisp_directory_file_name(
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    let bytes = filename.as_bytes();
    if bytes.is_empty() {
        // Fdirectory_file_name allocates a fresh string.
        return file_name_lisp_from_bytes(Vec::new(), filename.is_multibyte());
    }
    // GNU `directory_file_name` (src/fileio.c:681-701): strip trailing
    // `IS_DIRECTORY_SEP` except for `/`, `//`, and DOS_NT drive roots `c:/`,
    // then run `dostounix_filename` under DOS_NT.
    let mut srclen = bytes.len();
    if !(srclen == 2
        && file_name_directory_separator_byte(bytes[0])
        && file_name_directory_separator_byte(bytes[1]))
    {
        while srclen > 1
            && !(cfg!(windows) && srclen > 2 && bytes[srclen - 2] == b':')
            && file_name_directory_separator_byte(bytes[srclen - 1])
        {
            srclen -= 1;
        }
    }
    #[cfg(windows)]
    let out = {
        let mut out = bytes[..srclen].to_vec();
        dostounix_filename_bytes(&mut out);
        out
    };
    #[cfg(not(windows))]
    let out = bytes[..srclen].to_vec();
    file_name_lisp_from_bytes(out, filename.is_multibyte())
}

/// HOME for `expand-file-name`, as Emacs-internal-encoding bytes to feed the
/// byte-native expansion core without a storage-String detour.
pub(crate) fn home_directory_for_expand_file_name(eval: &Context) -> Option<Vec<u8>> {
    home_directory_from_process_environment(eval.variables(), eval.edit.buffers.current_buffer())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn lisp_string_runtime_eq(
    left: &neovm_value::heap_types::LispString,
    right: &neovm_value::heap_types::LispString,
) -> bool {
    left.as_bytes() == right.as_bytes()
}

fn lisp_file_name_is_ascii_text(
    filename: &neovm_value::heap_types::LispString,
    text: &[u8],
) -> bool {
    filename.as_bytes() == text
}

fn lisp_directory_name_p(filename: &neovm_value::heap_types::LispString) -> bool {
    filename
        .as_bytes()
        .last()
        .is_some_and(|&byte| file_name_directory_separator_byte(byte))
}

fn lisp_string_strip_ascii_prefix(
    value: &neovm_value::heap_types::LispString,
    prefix: &[u8],
) -> Option<neovm_value::heap_types::LispString> {
    let rest = value.as_bytes().strip_prefix(prefix)?;
    Some(if value.is_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(rest.to_vec())
    } else {
        neovm_value::heap_types::LispString::from_unibyte(rest.to_vec())
    })
}

fn expand_cp_target_lisp_for_eval(
    eval: &Context,
    file: &neovm_value::heap_types::LispString,
    newname: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    if lisp_directory_name_p(newname) {
        let resolved_dir = resolve_filename_lisp_for_eval(eval, newname);
        expand_file_name_lisp(&lisp_file_name_nondirectory(file), Some(&resolved_dir))
    } else {
        resolve_filename_lisp_for_eval(eval, newname)
    }
}

fn expand_and_dir_to_file_lisp_for_eval(
    eval: &Context,
    filename: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    let absname = resolve_filename_lisp_for_eval(eval, filename);
    if absname.sbytes() > 1 && lisp_directory_name_p(&absname) {
        lisp_directory_file_name(&absname)
    } else {
        absname
    }
}

fn expand_file_name_lisp_for_file_predicate(
    eval: &mut Context,
    filename: &neovm_value::heap_types::LispString,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let expanded =
        builtin_expand_file_name(eval, vec![Value::heap_string(filename.clone()), Value::NIL])?;
    expect_lisp_filename_string_strict(&expanded)
}

fn expand_and_dir_to_file_lisp_for_file_predicate(
    eval: &mut Context,
    filename: &neovm_value::heap_types::LispString,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let absname = expand_file_name_lisp_for_file_predicate(eval, filename)?;
    if absname.sbytes() > 1 && lisp_directory_name_p(&absname) {
        let value = builtin_directory_file_name(eval, vec![Value::heap_string(absname)])?;
        expect_lisp_filename_string_strict(&value)
    } else {
        Ok(absname)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn lisp_files_splice_dirname_file(
    dirname: &neovm_value::heap_types::LispString,
    file: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    if lisp_file_name_absolute_system_p(file) {
        file.clone()
    } else {
        concat_file_name_lisp(dirname, file)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_temp_prefix(value: &Value) -> Result<neovm_value::heap_types::LispString, Flow> {
    match value.kind() {
        ValueKind::String => Ok(value
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone()),
        ValueKind::Nil | ValueKind::Cons | ValueKind::Veclike(VecLikeType::Vector) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), *value],
        )),
    }
}

fn parse_timestamp_arg(value: &Value) -> Result<UnixTimestamp, Flow> {
    UnixTimestamp::try_from(value)
}

fn representable_file_timestamp(time: std::time::SystemTime) -> Option<UnixTimestamp> {
    match UnixTimestamp::try_from(time) {
        Ok(timestamp) => Some(timestamp),
        Err(TimestampError::OutOfRange) => None,
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn validate_file_truename_counter(counter: &Value) -> Result<(), Flow> {
    if counter.is_nil() {
        return Ok(());
    }
    if !counter.is_list() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *counter],
        ));
    }
    if counter.is_cons() {
        let first = counter.cons_car();
        // Mirrors GNU `NUMBERP` which accepts bignums in addition
        // to fixnums and floats.
        if !(first.is_number() || first.as_char().is_some()) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("number-or-marker-p"), first],
            ));
        }
    }
    Ok(())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn temporary_file_directory_for_eval(
    eval: &Context,
) -> Option<neovm_value::heap_types::LispString> {
    let val = eval.builtin_var_value_by_name("temporary-file-directory")?;
    val.as_lisp_string().cloned()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn make_temp_file_impl(
    eval: &neovm_eval::emacs_core::eval::Context,
    temp_dir: &neovm_value::heap_types::LispString,
    prefix: &neovm_value::heap_types::LispString,
    dir_flag: bool,
    suffix: &neovm_value::heap_types::LispString,
    text: Option<&[u8]>,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    let absolute_prefix = temp_file_absolute_prefix(temp_dir, prefix);
    make_temp_file_internal_impl(
        eval,
        &absolute_prefix,
        TempCreateKind::from_dir_flag(dir_flag),
        suffix,
        text,
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn temp_file_absolute_prefix(
    temp_dir: &neovm_value::heap_types::LispString,
    prefix: &neovm_value::heap_types::LispString,
) -> neovm_value::heap_types::LispString {
    // A non-absolute PREFIX is resolved against `temporary-file-directory`;
    // `lisp_file_name_to_path_buf().is_absolute()` mirrors the old
    // `Path::new(prefix).is_absolute()` check while keeping raw bytes intact.
    if lisp_file_name_to_path_buf(prefix).is_absolute() {
        prefix.clone()
    } else {
        lisp_file_name_as_directory(temp_dir).concat(prefix)
    }
}

#[derive(Clone, Copy)]
enum TempCreateKind {
    File,
    Directory,
    NoCreate,
}

impl TempCreateKind {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn from_dir_flag(dir_flag: bool) -> Self {
        if dir_flag {
            Self::Directory
        } else {
            Self::File
        }
    }

    fn error_action(self) -> &'static str {
        match self {
            Self::File => "Creating file with prefix",
            Self::Directory => "Creating directory with prefix",
            Self::NoCreate => "Creating file name with prefix",
        }
    }
}

/// Build the `OpenOptions` used to create a temporary file exclusively.
///
/// GNU's `make-temp-file-internal` (src/fileio.c) calls gnulib `gen_tempname`
/// (lib/tempname.c), whose `try_file` opens with
/// `open(..., O_RDWR | O_CREAT | O_EXCL, S_IRUSR | S_IWUSR)`, i.e. mode 0600
/// before umask.  The docstring guarantees the file is "created with access
/// mode bits that limit access to the current user."  On Unix we replicate the
/// explicit 0600 mode so the resulting file is private (subject to umask, just
/// like GNU); other platforms keep the libstd default.
fn private_temp_file_open_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Create a temporary directory with GNU's private mode bits.
///
/// gnulib `gen_tempname` `try_dir` calls `mkdir(..., S_IRWXU)`, i.e. mode 0700
/// before umask.  On Unix we mirror that explicit 0700 mode; other platforms
/// fall back to `fs::create_dir`.
fn create_private_temp_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn make_temp_file_internal_impl(
    eval: &neovm_eval::emacs_core::eval::Context,
    prefix: &neovm_value::heap_types::LispString,
    kind: TempCreateKind,
    suffix: &neovm_value::heap_types::LispString,
    text: Option<&[u8]>,
) -> Result<neovm_value::heap_types::LispString, Flow> {
    const TEMP_FILE_ATTEMPTS: usize = 62 * 62 * 62;

    // GNU `Fmake_temp_file_internal` first ENCODE_FILEs PREFIX and SUFFIX, so
    // the on-disk name is built from file-name bytes.  Mirror that: encode both
    // to unibyte file-name bytes, build the candidate, and DECODE_FILE the
    // chosen name before returning so a non-ASCII PREFIX comes back multibyte.
    let file_name_coding =
        coding_system_value_to_name(&eval.visible_variable_value_or_nil("file-name-coding-system"))
            .or_else(|| {
                coding_system_value_to_name(
                    &eval.visible_variable_value_or_nil("default-file-name-coding-system"),
                )
            });
    let eol_conversion = eval.eol_conversion();
    let encode_file =
        |s: &neovm_value::heap_types::LispString| -> neovm_value::heap_types::LispString {
            match &file_name_coding {
                Some(name) => neovm_value::heap_types::LispString::from_unibyte(
                    neovm_text::encoding::encode_lisp_string(s, name, eol_conversion),
                ),
                None => neovm_value::heap_types::LispString::from_unibyte(s.as_bytes().to_vec()),
            }
        };
    let encoded_prefix = encode_file(prefix);
    let encoded_suffix = encode_file(suffix);

    for _ in 0..TEMP_FILE_ATTEMPTS {
        // GNU `Fmake_temp_file_internal` builds PREFIX + "XXXXXX" + SUFFIX as the
        // candidate name; keep the raw file-name bytes intact (the random nonce
        // is ASCII) instead of round-tripping through a UTF-8 String.
        let nonce =
            neovm_value::heap_types::LispString::from_unibyte(make_temp_name_suffix().into_bytes());
        let candidate = encoded_prefix.concat(&nonce).concat(&encoded_suffix);
        let candidate_path = lisp_file_name_to_path_buf(&candidate);
        let candidate_display = neovm_value::emacs_char::to_utf8_lossy(candidate.as_bytes());

        // GNU `val = DECODE_FILE (val)` (fileio.c:809): the returned name is the
        // *decoded* multibyte string, so a non-ASCII PREFIX round-trips back to
        // its char form rather than leaking raw file-name bytes.
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU make-temp-file primitive: creates the private temp file the caller named, with GNU semantics; not the artifact publication seam."
        )]
        match kind {
            TempCreateKind::Directory => match create_private_temp_dir(&candidate_path) {
                Ok(()) => {
                    return Ok(decode_file_name_lisp(eval, candidate.as_bytes()));
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(signal_file_io_path(
                        err,
                        kind.error_action(),
                        &candidate_display,
                    ));
                }
            },
            TempCreateKind::File => match private_temp_file_open_options().open(&candidate_path) {
                Ok(mut file) => {
                    if let Some(contents) = text {
                        file.write_all(contents).map_err(|err| {
                            signal_file_io_path(err, "Writing to", &candidate_display)
                        })?;
                    }
                    return Ok(decode_file_name_lisp(eval, candidate.as_bytes()));
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(signal_file_io_path(
                        err,
                        kind.error_action(),
                        &candidate_display,
                    ));
                }
            },
            TempCreateKind::NoCreate => match fs::symlink_metadata(&candidate_path) {
                Ok(_) => continue,
                // GNU gen_tempname(GT_NOCREATE) accepts lstat ENOENT. On
                // Windows stat_worker also reports invalid native names as
                // ENOENT (w32.c:5384-5391, 5663-5688), so use the shared GNU
                // errno mapping rather than Rust's platform error category.
                Err(err)
                    if crate::emacs_core::errno::Errno::from_io(&err).get() == libc::ENOENT =>
                {
                    return Ok(decode_file_name_lisp(eval, candidate.as_bytes()));
                }
                Err(err) => {
                    return Err(signal_file_io_path(
                        err,
                        kind.error_action(),
                        &candidate_display,
                    ));
                }
            },
        }
    }

    Err(signal(
        LispCondition::FileError,
        vec![Value::string("Cannot create temporary file")],
    ))
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_temp_file_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_make_temp_file_internal_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_make_temp_file_internal_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("make-temp-file-internal", &args, 4)?;
    let prefix = expect_lisp_string_strict(&args[0])?;
    let suffix = expect_lisp_string_strict(&args[2])?;
    let kind = if args[1].is_nil() {
        TempCreateKind::File
    } else if args[1].as_int() == Some(0) {
        TempCreateKind::NoCreate
    } else {
        TempCreateKind::Directory
    };
    let text = if args[3].is_string() {
        args[3].as_lisp_string().cloned()
    } else {
        None
    };
    let path = make_temp_file_internal_impl(
        eval,
        &prefix,
        kind,
        &suffix,
        text.as_ref().map(|t| t.as_bytes()),
    )?;
    Ok(Value::heap_string(path))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn split_nearby_temp_prefix(
    prefix: &neovm_value::heap_types::LispString,
) -> Option<(
    neovm_value::heap_types::LispString,
    neovm_value::heap_types::LispString,
)> {
    let path = lisp_file_name_to_path_buf(prefix);
    if !path.is_absolute() {
        return None;
    }
    let file_name = path.file_name()?;
    if file_name.is_empty() {
        return None;
    }
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() || parent == Path::new(".") {
        return None;
    }
    Some((
        path_to_lisp_file_name(parent),
        path_to_lisp_file_name(Path::new(file_name)),
    ))
}

fn make_temp_name_suffix() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let nonce = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mut value = now ^ nonce.rotate_left(7);
    let mut out = [b'a'; 6];
    for slot in &mut out {
        let idx = (value % ALPHABET.len() as u64) as usize;
        *slot = ALPHABET[idx];
        value = value / ALPHABET.len() as u64 + 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// GNU fileio.c:1301-1371 returns the current working NAME only when the
// absolute spelling needs no normalization. Equal output bytes do not imply
// this path: Unix /.. is normalized into a fresh string with the same bytes.
fn expand_file_name_can_return_working_name(bytes: &[u8]) -> bool {
    #[cfg(windows)]
    {
        // DOS_NT additionally handles drive/UNC, /: escape, separator and
        // downcase rules. Keep the existing allocating Windows native path;
        // a Unix spelling predicate cannot establish its identity contract.
        let _ = bytes;
        false
    }
    #[cfg(not(windows))]
    {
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
                || (rest.first() == Some(&b'/') && (index != 0 || rest.get(1) == Some(&b'/')))
            {
                return false;
            }
        }
        true
    }
}

/// `(expand-file-name NAME &optional DEFAULT-DIRECTORY)` — falls back
/// to dynamic `default-directory` when DEFAULT-DIRECTORY is omitted
/// or nil.
#[doc(hidden)]
#[inline]
pub fn builtin_expand_file_name(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_expand_file_name_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_expand_file_name_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("expand-file-name", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("expand-file-name"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let mut roots = NativeFileRoots::enter(eval);
    let result = {
        let eval = roots.context();
        (|| {
            let mut name = args[0];
            let default_arg = args.get(1).copied().unwrap_or(Value::NIL);
            eval.push_specpdl_root(name);
            eval.push_specpdl_root(default_arg);
            // GNU checks the original input before any handler. A handler's
            // returned string is type-checked, not revalidated as an input.
            expect_lisp_filename_string_strict(&name)?;
            let operation = Value::symbol("expand-file-name");
            eval.push_specpdl_root(operation);
            let name_handler = {
                let string = eval.expect_lisp_string(name)?;
                find_file_name_handler_lisp_for_eval(eval, string, operation)
            };
            if !name_handler.is_nil() {
                eval.push_specpdl_root(name_handler);
                let result =
                    eval.funcall_general(name_handler, vec![operation, name, default_arg])?;
                return file_name_handler_string_or_error(result);
            }

            let mut default_dir = if default_arg.is_nil() {
                implicit_default_directory_value_for_expand_file_name(eval)?
            } else if default_arg.is_string() {
                default_arg
            } else {
                Value::heap_string(fallback_root_default_directory())
            };
            eval.push_specpdl_root(default_dir);
            expect_lisp_filename_string_strict(&default_dir)?;
            // GNU's recursion guard compares the selected objects, not their
            // contents. Keep both Values alive if default expansion calls Lisp.
            let default_dir_eq_name = eq_value(&default_dir, &name);
            let default_handler = {
                let string = eval.expect_lisp_string(default_dir)?;
                find_file_name_handler_lisp_for_eval(eval, string, operation)
            };
            if !default_handler.is_nil() {
                eval.push_specpdl_root(default_handler);
                let result =
                    eval.funcall_general(default_handler, vec![operation, name, default_dir])?;
                return file_name_handler_string_or_error(result);
            }

            let default_dir_is_absolute = {
                let string = eval.expect_lisp_string(default_dir)?;
                lisp_file_name_absolute_system_p(string)
            };
            if !default_dir_is_absolute && !default_dir_eq_name {
                default_dir = builtin_expand_file_name(eval, vec![default_dir, Value::NIL])?;
                eval.push_specpdl_root(default_dir);
                expect_lisp_filename_string_strict(&default_dir)?;
                let default_handler = {
                    let string = eval.expect_lisp_string(default_dir)?;
                    find_file_name_handler_lisp_for_eval(eval, string, operation)
                };
                if !default_handler.is_nil() {
                    eval.push_specpdl_root(default_handler);
                    let result =
                        eval.funcall_general(default_handler, vec![operation, name, default_dir])?;
                    return file_name_handler_string_or_error(result);
                }
            }

            // GNU harmonizes storage kinds only after all directory/handler
            // phases. Re-read live Values: a recursive default handler may
            // have changed NAME since the original input check.
            let (name_multibyte, name_ascii, directory_multibyte, directory_ascii) = {
                let name_string = eval.expect_lisp_string(name)?;
                let directory_string = eval.expect_lisp_string(default_dir)?;
                (
                    name_string.is_multibyte(),
                    name_string.is_ascii(),
                    directory_string.is_multibyte(),
                    directory_string.is_ascii(),
                )
            };
            if name_multibyte != directory_multibyte {
                if name_multibyte {
                    if name_ascii || !directory_ascii {
                        let bytes = eval.expect_lisp_string(name)?.as_bytes().to_vec();
                        name = Value::heap_string(file_name_lisp_from_bytes(bytes, false));
                        eval.push_specpdl_root(name);
                    } else {
                        let bytes = eval.expect_lisp_string(default_dir)?.as_bytes().to_vec();
                        default_dir = Value::heap_string(file_name_lisp_from_bytes(bytes, true));
                        eval.push_specpdl_root(default_dir);
                    }
                } else if name_ascii {
                    let bytes = eval.expect_lisp_string(name)?.as_bytes().to_vec();
                    name = Value::heap_string(file_name_lisp_from_bytes(bytes, true));
                    eval.push_specpdl_root(name);
                } else {
                    let bytes = eval.expect_lisp_string(default_dir)?.as_bytes().to_vec();
                    default_dir = Value::heap_string(file_name_lisp_from_bytes(bytes, false));
                    eval.push_specpdl_root(default_dir);
                }
            }

            let (bytes, multibyte) = {
                let name_string = eval.expect_lisp_string(name)?;
                let directory_string = eval.expect_lisp_string(default_dir)?;
                // The input was checked before callbacks. GNU's native scan
                // stops at a NUL that later callback mutation may introduce;
                // a fast return still preserves the complete working object.
                let name_bytes = name_string
                    .as_bytes()
                    .split(|byte| *byte == 0)
                    .next()
                    .unwrap_or_default();
                if expand_file_name_can_return_working_name(name_bytes) {
                    return Ok(name);
                }
                let home_dir = home_directory_for_expand_file_name(eval);
                (
                    expand_file_name_bytes_with_home(
                        name_bytes,
                        Some(directory_string.as_bytes()),
                        home_dir.as_deref(),
                        false,
                    ),
                    name_string.is_multibyte(),
                )
            };
            let result = Value::heap_string(file_name_lisp_from_bytes(bytes, multibyte));
            eval.push_specpdl_root(result);
            #[cfg(not(windows))]
            {
                // A newly canonical spelling can acquire a handler even
                // though NAME and its default directory had none. Windows
                // retains its old allocating path until its distinct native
                // fast-return conditions and this dispatch are ported together.
                let result_handler = {
                    let string = eval.expect_lisp_string(result)?;
                    find_file_name_handler_lisp_for_eval(eval, string, operation)
                };
                if !result_handler.is_nil() {
                    eval.push_specpdl_root(result_handler);
                    let handled =
                        eval.funcall_general(result_handler, vec![operation, result, default_dir])?;
                    return file_name_handler_string_or_error(handled);
                }
            }
            Ok(result)
        })()
    };
    drop(roots);
    result
}

/// (make-temp-name PREFIX) -> string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_make_temp_name(
    eval: &neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_make_temp_name_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_make_temp_name_slice(
    eval: &neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("make-temp-name", &args, 1)?;
    let prefix = expect_lisp_string_strict(&args[0])?;
    let path = make_temp_file_internal_impl(
        eval,
        &prefix,
        TempCreateKind::NoCreate,
        &empty_file_name_lisp_string(),
        None,
    )?;
    Ok(Value::heap_string(path))
}

/// (next-read-file-uses-dialog-p) -> t or nil
///
/// Mirrors GNU `Fnext_read_file_uses_dialog_p` (`src/fileio.c:6556-6572`).
#[doc(hidden)]
pub(crate) fn builtin_next_read_file_uses_dialog_p(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("next-read-file-uses-dialog-p", &args, 0)?;
    let last_nonmenu_event = eval
        .builtin_var_value_by_name("last-nonmenu-event")
        .unwrap_or(Value::NIL);
    if !(last_nonmenu_event.is_nil() || last_nonmenu_event.is_cons()) {
        return Ok(Value::NIL);
    }
    let use_dialog_box = eval
        .builtin_var_value_by_name("use-dialog-box")
        .is_some_and(|v| v.is_truthy());
    if !use_dialog_box {
        return Ok(Value::NIL);
    }
    let use_file_dialog = eval
        .builtin_var_value_by_name("use-file-dialog")
        .is_some_and(|v| v.is_truthy());
    if !use_file_dialog {
        return Ok(Value::NIL);
    }
    let has_window_system = eval
        .frame_manager()
        .selected_frame()
        .is_some_and(|frame| frame.effective_window_system().is_some());
    Ok(Value::bool_val(has_window_system))
}

/// (unhandled-file-name-directory FILENAME) -> directory string
#[inline]
pub(crate) fn builtin_unhandled_file_name_directory(args: Vec<Value>) -> EvalResult {
    builtin_unhandled_file_name_directory_slice(&args)
}

pub(crate) fn builtin_unhandled_file_name_directory_slice(args: &[Value]) -> EvalResult {
    expect_args("unhandled-file-name-directory", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    Ok(Value::heap_string(lisp_file_name_as_directory(&filename)))
}

/// (unhandled-file-name-directory FILENAME) -> directory string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[inline]
pub(crate) fn builtin_unhandled_file_name_directory_eval(
    eval: &mut Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_unhandled_file_name_directory_eval_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_unhandled_file_name_directory_eval_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("unhandled-file-name-directory", &args, 1)?;
    if let Some(result) = dispatch_file_handler(eval, "unhandled-file-name-directory", &args)? {
        return Ok(file_name_handler_string_or_nil(result));
    }
    builtin_unhandled_file_name_directory_slice(args)
}

/// Context-aware variant of `make-temp-file` that honors dynamic
/// `temporary-file-directory`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_temp_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("make-temp-file", &args, 1)?;
    if args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-temp-file"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let prefix = expect_temp_prefix(&args[0])?;
    let dir_flag = args.get(1).is_some_and(|value| value.is_truthy());
    let suffix = match args.get(2) {
        None => empty_file_name_lisp_string(),
        Some(v) if v.is_nil() => empty_file_name_lisp_string(),
        Some(value) => expect_lisp_string_strict(value)?,
    };
    let text = match args.get(3) {
        None => None,
        Some(v) if v.is_nil() => None,
        Some(v) if v.is_string() => v.as_lisp_string().cloned(),
        Some(_) => None,
    };
    let temp_dir = temporary_file_directory_for_eval(eval)
        .unwrap_or_else(|| path_to_lisp_file_name(&std::env::temp_dir()));

    let path = make_temp_file_impl(
        eval,
        &temp_dir,
        &prefix,
        dir_flag,
        &suffix,
        text.as_ref().map(|t| t.as_bytes()),
    )?;
    Ok(Value::heap_string(path))
}

/// Context-aware variant of `make-nearby-temp-file` that resolves relative
/// directory-containing prefixes against dynamic/default `default-directory`
/// and honors dynamic `temporary-file-directory` fallback.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_nearby_temp_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("make-nearby-temp-file", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-nearby-temp-file"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let prefix = expect_temp_prefix(&args[0])?;
    let dir_flag = args.get(1).is_some_and(|value| value.is_truthy());
    let suffix = match args.get(2) {
        None => empty_file_name_lisp_string(),
        Some(v) if v.is_nil() => empty_file_name_lisp_string(),
        Some(value) => expect_lisp_string_strict(value)?,
    };
    let fallback_temp_dir = temporary_file_directory_for_eval(eval)
        .unwrap_or_else(|| path_to_lisp_file_name(&std::env::temp_dir()));
    let (temp_dir, file_prefix) =
        split_nearby_temp_prefix(&prefix).unwrap_or_else(|| (fallback_temp_dir, prefix.clone()));

    let path = make_temp_file_impl(eval, &temp_dir, &file_prefix, dir_flag, &suffix, None)?;
    Ok(Value::heap_string(path))
}

/// `(file-truename FILENAME)` — resolves FILENAME against
/// dynamic/default `default-directory` and follows symlinks.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_file_truename(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-truename", &args)? {
        return Ok(result);
    }
    expect_min_args("file-truename", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("file-truename"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let filename = expect_lisp_string_strict(&args[0])?;
    if let Some(counter) = args.get(1) {
        validate_file_truename_counter(counter)?;
    }

    let default_dir = default_directory_lisp_for_eval(eval);
    Ok(Value::heap_string(file_truename_lisp(
        &filename,
        default_dir.as_ref(),
    )?))
}

/// (file-name-directory FILENAME) -> string or nil
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_directory(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_name_directory_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_directory_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-name-directory", &args)? {
        return Ok(file_name_handler_string_or_nil(result));
    }
    expect_args("file-name-directory", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    match lisp_file_name_directory(&filename) {
        Some(dir) => Ok(Value::heap_string(dir)),
        None => Ok(Value::NIL),
    }
}

/// (file-name-nondirectory FILENAME) -> string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_nondirectory(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_name_nondirectory_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_nondirectory_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-name-nondirectory", &args)? {
        return file_name_handler_string_or_error(result);
    }
    expect_args("file-name-nondirectory", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    Ok(Value::heap_string(lisp_file_name_nondirectory(&filename)))
}

/// (file-name-as-directory FILENAME) -> string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_as_directory(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_name_as_directory_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_as_directory_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-name-as-directory", &args)? {
        return file_name_handler_string_or_error(result);
    }
    expect_args("file-name-as-directory", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    Ok(Value::heap_string(lisp_file_name_as_directory(&filename)))
}

/// (directory-file-name FILENAME) -> string
#[doc(hidden)]
#[inline]
pub fn builtin_directory_file_name(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_directory_file_name_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_directory_file_name_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "directory-file-name", &args)? {
        return file_name_handler_string_or_error(result);
    }
    expect_args("directory-file-name", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    Ok(Value::heap_string(lisp_directory_file_name(&filename)))
}

/// (file-name-concat DIRECTORY &rest COMPONENTS) -> string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_concat(args: Vec<Value>) -> EvalResult {
    builtin_file_name_concat_slice(&args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_concat_slice(args: &[Value]) -> EvalResult {
    expect_min_args("file-name-concat", &args, 1)?;

    let mut parts: Vec<neovm_value::heap_types::LispString> = Vec::new();
    for value in args {
        match value.kind() {
            ValueKind::Nil => {}
            ValueKind::String => {
                let s = value
                    .as_lisp_string()
                    .expect("ValueKind::String must carry LispString payload")
                    .clone();
                if !s.as_bytes().is_empty() {
                    parts.push(s);
                }
            }
            _other => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), *value],
                ));
            }
        }
    }

    let refs: Vec<&neovm_value::heap_types::LispString> = parts.iter().collect();
    Ok(Value::heap_string(file_name_concat_lisp(&refs)))
}

/// (file-name-absolute-p FILENAME) -> t or nil
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_absolute_p(args: Vec<Value>) -> EvalResult {
    builtin_file_name_absolute_p_slice(&args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_absolute_p_slice(args: &[Value]) -> EvalResult {
    expect_args("file-name-absolute-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    Ok(Value::bool_val(file_name_absolute_bytes_p(
        filename.as_bytes(),
    )))
}

/// (directory-name-p NAME) -> t or nil
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_directory_name_p(args: Vec<Value>) -> EvalResult {
    builtin_directory_name_p_slice(&args)
}

#[doc(hidden)]
pub(crate) fn builtin_directory_name_p_slice(args: &[Value]) -> EvalResult {
    expect_args("directory-name-p", &args, 1)?;
    let name = expect_lisp_string_strict(&args[0])?;
    Ok(Value::bool_val(name.as_bytes().last().is_some_and(
        |&byte| file_name_directory_separator_byte(byte),
    )))
}

/// (substitute-in-file-name FILENAME) -> string
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_substitute_in_file_name(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_substitute_in_file_name_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_substitute_in_file_name_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("substitute-in-file-name", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;

    if let Some(result) = dispatch_file_handler(eval, "substitute-in-file-name", &args)? {
        return file_name_handler_string_or_error(result);
    }

    // GNU `Fsubstitute_in_file_name` (src/fileio.c:2092-2124): normalize
    // separators and drive letter via `dostounix_filename` under DOS_NT before
    // checking embedded absolute names or invoking `substitute-env-in-file-name`.
    #[cfg(windows)]
    let (filename, working_arg) = {
        let mut normalized = filename.as_bytes().to_vec();
        dostounix_filename_bytes(&mut normalized);
        if normalized != filename.as_bytes() {
            let ls = file_name_lisp_from_bytes(normalized, filename.is_multibyte());
            let val = Value::heap_string(ls.clone());
            (ls, val)
        } else {
            (filename, args[0])
        }
    };
    #[cfg(not(windows))]
    let working_arg = args[0];

    if let Some(idx) = embedded_absfilename_start(filename.as_bytes()) {
        let suffix =
            file_name_lisp_from_bytes(filename.as_bytes()[idx..].to_vec(), filename.is_multibyte());
        return builtin_substitute_in_file_name_slice(eval, &[Value::heap_string(suffix)]);
    }

    let mut result = working_arg;
    if eval
        .obarray()
        .symbol_function("substitute-env-in-file-name")
        .is_some()
    {
        result = eval.funcall_general(
            Value::symbol("substitute-env-in-file-name"),
            vec![working_arg],
        )?;
        expect_lisp_string_strict(&result)?;
    }

    let result_string = result
        .as_lisp_string()
        .expect("substitute-in-file-name result was checked as a string");
    if let Some(idx) = embedded_absfilename_start(result_string.as_bytes()) {
        let trimmed = trim_embedded_absfilename_bytes(result_string.as_bytes()[idx..].to_vec());
        Ok(Value::heap_string(file_name_lisp_from_bytes(
            trimmed,
            result_string.is_multibyte(),
        )))
    } else {
        Ok(result)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn default_directory_lisp_for_eval(eval: &Context) -> Option<neovm_value::heap_types::LispString> {
    default_directory_lisp_in_state(eval.variables(), &[], &eval.edit.buffers)
}

fn raw_default_directory_value_for_eval(eval: &Context) -> Option<Value> {
    eval.variables()
        .value_in_buffer_by_name(eval.edit.buffers.current_buffer(), "default-directory")
}

fn invocation_directory_absolute_value_for_eval(eval: &Context) -> Option<Value> {
    let value = eval.builtin_var_value_by_name("invocation-directory")?;
    let filename = value.as_lisp_string()?;
    if lisp_file_name_absolute_system_p(filename) {
        Some(value)
    } else {
        None
    }
}

fn implicit_default_directory_value_for_expand_file_name(eval: &mut Context) -> EvalResult {
    let Some(value) = raw_default_directory_value_for_eval(eval) else {
        return Ok(Value::heap_string(fallback_root_default_directory()));
    };
    if value.is_nil() {
        return Ok(Value::heap_string(fallback_root_default_directory()));
    }
    let filename = eval.lisp_string(value).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })?;
    if lisp_file_name_absolute_system_p(filename) {
        return Ok(value);
    }
    let absdir = invocation_directory_absolute_value_for_eval(eval)
        .unwrap_or_else(|| Value::heap_string(fallback_root_default_directory()));
    builtin_expand_file_name(eval, vec![value, absdir])
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn file_error_symbol(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::NotFound => "file-missing",
        ErrorKind::AlreadyExists => "file-already-exists",
        ErrorKind::PermissionDenied => "permission-denied",
        _ => "file-error",
    }
}

/// Faithful port of GNU `get_file_errno_data` + `report_file_errno`
/// (`src/fileio.c`).  Signals a `file-error`-family condition whose DATA
/// matches GNU exactly:
///
/// * `STRERROR` is the bare libc `strerror` text (no Rust "(os error N)").
/// * For `EEXIST` the DATA is `(file-already-exists STRERROR . NAME)` — the
///   ACTION string is *omitted* (GNU's `Fcons (Qfile_already_exists, errdata)`).
/// * Otherwise the DATA is `(SYMBOL ACTION STRERROR . NAME)` where SYMBOL is
///   `file-missing` (ENOENT), `permission-denied` (EACCES), else `file-error`.
///
/// `name_items` holds the flat NAME tail GNU would carry: one filename, or the
/// two-element `(file newname)` list.  Each element is appended verbatim.
fn get_file_errno_data_from_errno(
    errno: crate::emacs_core::errno::Errno,
    action: &str,
    name_items: Vec<Value>,
) -> Flow {
    let strerror = errno.message();
    if errno.get() == libc::EEXIST {
        // `(file-already-exists STRERROR . NAME)` — no ACTION prefix.
        let mut data = vec![Value::string(strerror)];
        data.extend(name_items);
        signal(LispCondition::FileAlreadyExists, data)
    } else {
        let symbol = match errno.get() {
            libc::ENOENT => "file-missing",
            libc::EACCES => "permission-denied",
            _ => "file-error",
        };
        let mut data = vec![Value::string(action), Value::string(strerror)];
        data.extend(name_items);
        signal(symbol, data)
    }
}

fn get_file_errno_data(err: &std::io::Error, action: &str, name_items: Vec<Value>) -> Flow {
    get_file_errno_data_from_errno(
        crate::emacs_core::errno::Errno::from_io(err),
        action,
        name_items,
    )
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn signal_file_io_error(err: std::io::Error, context: String) -> Flow {
    let symbol = file_error_symbol(err.kind());
    signal(symbol, vec![Value::string(format!("{context}: {err}"))])
}

fn signal_file_io_path(err: std::io::Error, action: &str, path: &str) -> Flow {
    signal_file_io_error(err, format!("{action} {path}"))
}

fn signal_directory_files_error(
    err: DirectoryFilesError,
    _dir: &neovm_value::heap_types::LispString,
) -> Flow {
    match err {
        #[cfg(not(unix))]
        DirectoryFilesError::Io { action, err } => {
            signal_file_action_error_value(err, action, Value::heap_string(_dir.clone()))
        }
        DirectoryFilesError::Flow(flow) => flow,
        DirectoryFilesError::InvalidRegexp(msg) => {
            signal(LispCondition::InvalidRegexp, vec![Value::string(msg)])
        }
        DirectoryFilesError::MatchSyntax(error) => error.into_signal(),
    }
}

#[doc(hidden)]
pub fn signal_file_action_error_value(err: std::io::Error, action: &str, path: Value) -> Flow {
    get_file_errno_data(&err, action, vec![path])
}

pub(crate) fn signal_file_action_error_pair_values(
    err: std::io::Error,
    action: &str,
    left: Value,
    right: Value,
) -> Flow {
    get_file_errno_data(&err, action, vec![left, right])
}

fn signal_existing_path_value(path: &Path, value: Value) -> Flow {
    if fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
    {
        signal(
            LispCondition::FileError,
            vec![Value::string("File is a directory"), value],
        )
    } else {
        signal(
            LispCondition::FileAlreadyExists,
            vec![Value::string("File already exists"), value],
        )
    }
}

/// Faithful port of GNU `barf_or_query_if_file_exists` (`src/fileio.c`).
///
/// If FILENAME exists (or `known_to_exist` is set), either signal a
/// `file-already-exists` error or interactively ask the user whether to
/// proceed.  Mirrors the C control flow exactly:
///
/// * A directory at FILENAME always signals `file-error` with
///   "File is a directory".
/// * Non-interactive (`interactive == false`): signal `file-already-exists`
///   with the message "File already exists".
/// * Interactive: format the prompt
///   `"File <name> already exists; <querystring> anyway? "` and dispatch it
///   through `y-or-n-p` (when `quick`) or `yes-or-no-p`.  A negative answer
///   signals `file-already-exists` ("File already exists"); a positive answer
///   returns `Ok(())` so the caller proceeds to overwrite.
///
/// `absname` is the already-expanded filename (GNU calls this with the result
/// of `Fexpand_file_name`).  We keep it as a `LispString` so non-UTF-8
/// filenames are reproduced byte-for-byte in the prompt and the error data.
fn barf_or_query_if_file_exists(
    eval: &mut Context,
    absname: &LispString,
    known_to_exist: bool,
    querystring: &str,
    interactive: bool,
    quick: bool,
) -> Result<(), Flow> {
    let path = lisp_file_name_to_path_buf(absname);
    let absname_value = Value::heap_string(absname.clone());

    // `! known_to_exist && stat(...) == 0` in GNU: probe the file with a
    // non-symlink-following stat so a dangling symlink still counts as
    // existing, and so a directory is reported distinctly.
    let mut exists = known_to_exist;
    if !known_to_exist && let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.is_dir() {
            return Err(signal(
                LispCondition::FileError,
                vec![Value::string("File is a directory"), absname_value],
            ));
        }
        exists = true;
    }

    if !exists {
        return Ok(());
    }

    if !interactive {
        return Err(signal(
            LispCondition::FileAlreadyExists,
            vec![Value::string("File already exists"), absname_value],
        ));
    }

    // GNU: AUTO_STRING (format, "File %s already exists; %s anyway? ")
    //      tem = CALLN (Fformat, format, absname, build_string (querystring));
    // `y-or-n-p` / `yes-or-no-p` append the "(y or n) " / "(yes or no) "
    // suffix themselves, so we only build the leading sentence here.
    let mut prompt_bytes = b"File ".to_vec();
    prompt_bytes.extend_from_slice(absname.as_bytes());
    prompt_bytes.extend_from_slice(b" already exists; ");
    prompt_bytes.extend_from_slice(querystring.as_bytes());
    prompt_bytes.extend_from_slice(b" anyway? ");
    let prompt = if absname.is_multibyte() {
        Value::heap_string(LispString::from_emacs_bytes(prompt_bytes))
    } else {
        Value::heap_string(LispString::from_unibyte(prompt_bytes))
    };

    let answer = if quick {
        eval.apply(Value::symbol("y-or-n-p"), vec![prompt])?
    } else {
        eval.apply(Value::symbol("yes-or-no-p"), vec![prompt])?
    };

    if answer.is_nil() {
        return Err(signal(
            LispCondition::FileAlreadyExists,
            vec![Value::string("File already exists"), absname_value],
        ));
    }

    Ok(())
}

fn maybe_dispatch_resolved_file_handler(
    eval: &mut Context,
    operation_name: &str,
    first_lookup: Option<&neovm_value::heap_types::LispString>,
    second_lookup: Option<&neovm_value::heap_types::LispString>,
    mut call_args: Vec<Value>,
) -> Result<Option<Value>, Flow> {
    let operation_sym = Value::from_sym_id(intern(operation_name));
    if let Some(first) = first_lookup {
        let handler = find_file_name_handler_lisp_for_eval(eval, first, operation_sym);
        if !handler.is_nil() {
            call_args.insert(0, operation_sym);
            return Ok(Some(eval.funcall_general(handler, call_args)?));
        }
    }
    if let Some(second) = second_lookup {
        let handler = find_file_name_handler_lisp_for_eval(eval, second, operation_sym);
        if !handler.is_nil() {
            call_args.insert(0, operation_sym);
            return Ok(Some(eval.funcall_general(handler, call_args)?));
        }
    }
    Ok(None)
}

fn dispatch_expanded_file_handler(
    eval: &mut Context,
    operation_name: &str,
    filename: &neovm_value::heap_types::LispString,
) -> Result<Option<Value>, Flow> {
    maybe_dispatch_resolved_file_handler(
        eval,
        operation_name,
        Some(filename),
        None,
        vec![Value::heap_string(filename.clone())],
    )
}

#[cfg(unix)]
fn path_to_cstring(path: &Path) -> Result<CString, std::ffi::NulError> {
    CString::new(path.as_os_str().as_bytes())
}

fn file_exists_path(path: &Path) -> bool {
    path.exists()
}

fn file_readable_path(path: &Path) -> bool {
    #[cfg(unix)]
    {
        let Ok(c_path) = path_to_cstring(path) else {
            return false;
        };
        unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 }
    }

    #[cfg(not(unix))]
    {
        // GNU's Windows faccessat(R_OK) checks file attributes, so directories
        // are readable even though opening them as regular files fails.
        fs::metadata(path).is_ok()
    }
}

fn file_writable_path(path: &Path) -> bool {
    #[cfg(unix)]
    {
        let Ok(c_path) = path_to_cstring(path) else {
            return false;
        };
        if unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 } {
            return true;
        }
        if std::io::Error::last_os_error().kind() != ErrorKind::NotFound {
            return false;
        }
        let Some(parent) = path.parent() else {
            return false;
        };
        let Ok(c_parent) = path_to_cstring(parent) else {
            return false;
        };
        let mode = libc::W_OK | libc::X_OK;
        unsafe { libc::access(c_parent.as_ptr(), mode) == 0 }
    }

    #[cfg(not(unix))]
    {
        match fs::metadata(path) {
            // GNU's Windows faccessat(W_OK) is an attribute query: content
            // writability is denied only by FILE_ATTRIBUTE_READONLY.  In
            // particular, a directory must not be opened as a regular file.
            Ok(metadata) => !metadata.permissions().readonly(),
            // If FILENAME does not exist, GNU asks whether its parent is a
            // directory.  The parent's read-only attribute does not control
            // whether entries can be created within a Windows directory.
            Err(err) if err.kind() == ErrorKind::NotFound => {
                path.parent().is_some_and(Path::is_dir)
            }
            Err(_) => false,
        }
    }
}

pub(crate) fn file_accessible_directory_path(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }

    #[cfg(unix)]
    {
        let Ok(c_path) = path_to_cstring(path) else {
            return false;
        };
        let mode = libc::R_OK | libc::X_OK;
        unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
    }

    #[cfg(not(unix))]
    {
        fs::read_dir(path).is_ok()
    }
}

fn file_executable_path(path: &Path) -> bool {
    #[cfg(unix)]
    {
        let Ok(c_path) = path_to_cstring(path) else {
            return false;
        };
        unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
    }

    #[cfg(not(unix))]
    {
        path.exists()
    }
}

fn access_file_path(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let c_path = path_to_cstring(path).map_err(|err| {
            std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("embedded NUL in file name: {err}"),
            )
        })?;
        if unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 } {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    #[cfg(not(unix))]
    {
        fs::File::open(path).map(|_| ())
    }
}

fn file_directory_path(path: &Path) -> bool {
    path.is_dir()
}

fn file_regular_path(path: &Path) -> bool {
    path.is_file()
}

/// GNU `file_name_case_insensitive_err` (src/fileio.c:2647-2686).
///
/// `Some(true)`/`Some(false)` are GNU's `-1`/`0` answers; `None` is GNU's
/// `1`, "no answer for this path, climb to the parent and ask again".
#[cfg(target_vendor = "apple")]
fn file_name_case_insensitive_probe(path: &Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated path and pathconf only reads
    // it.
    let result = unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) };
    if result >= 0 {
        // GNU: `return - (res == 0)` -- 0 means case-insensitive.
        return Some(result == 0);
    }
    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
        // The file system could not answer; GNU assumes case-sensitivity on
        // macOS when the probe is inconclusive.
        Some(false)
    } else {
        None
    }
}

/// GNU's platform fallback when the C library cannot answer:
/// case-sensitive on every non-DOS system, insensitive on Windows.
#[cfg(not(target_vendor = "apple"))]
fn file_name_case_insensitive_probe(_path: &Path) -> Option<bool> {
    Some(cfg!(windows))
}

fn file_name_case_insensitive_path(path: &Path) -> bool {
    let mut probe = path.to_path_buf();
    loop {
        match file_name_case_insensitive_probe(&probe) {
            Some(answer) => return answer,
            None => {
                let Some(parent) = case_probe_parent(&probe) else {
                    return false;
                };
                if parent == probe {
                    return false;
                }
                probe = parent;
            }
        }
    }
}

/// GNU `Ffile_name_directory` (src/fileio.c) as the case probe's climb uses
/// it: the directory part of `path`, keeping its trailing separator.
///
/// A name that already ends in a separator IS its own directory part, so GNU
/// returns it unchanged and `file-name-case-insensitive-p`'s climb stops on
/// its `parent == filename` guard.  This is observable: on Darwin a missing
/// path reached through a directory form answers nil, while the same path
/// without the trailing separator climbs to the existing parent and answers
/// that filesystem's case behavior.
#[cfg(target_vendor = "apple")]
fn case_probe_parent(path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes.last() == Some(&b'/') {
        // The filesystem root is its own directory part; report no parent so
        // the caller's fixed-point guard terminates the climb.
        return path.parent().map(|_| path.to_path_buf());
    }
    let separator = bytes.iter().rposition(|byte| *byte == b'/')?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(
        &bytes[..separator + 1],
    )))
}

/// The non-Apple probe always answers (GNU compiles the climb only with
/// `_PC_CASE_INSENSITIVE`/`_PC_CASE_SENSITIVE`, i.e. Cygwin and macOS), so the
/// parent step is unreachable there.
#[cfg(not(target_vendor = "apple"))]
fn case_probe_parent(_path: &Path) -> Option<PathBuf> {
    None
}

fn file_modes_path(path: &Path, nofollow: bool) -> Option<u32> {
    stat_file_modes(path, nofollow).ok()
}

/// The mode bits `file_modes_path` reports, keeping the error of a failed
/// stat for callers that, like GNU, tell its errno values apart.
fn stat_file_modes(path: &Path, nofollow: bool) -> std::io::Result<u32> {
    let meta = if nofollow {
        fs::symlink_metadata(path)?
    } else {
        fs::metadata(path)?
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(meta.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        Ok(if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        })
    }
}

fn set_file_modes_path(path: &Path, mode: i64, nofollow: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if nofollow {
            let c_path = path_to_cstring(path).map_err(|err| {
                std::io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("embedded NUL in file name: {err}"),
                )
            })?;
            let result = unsafe {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    (mode as libc::mode_t) & 0o7777,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        } else {
            fs::set_permissions(path, fs::Permissions::from_mode((mode as u32) & 0o7777))
        }
    }

    #[cfg(not(unix))]
    {
        let _ = nofollow;
        let mut perms = fs::metadata(path)?.permissions();
        let writable = (mode & 0o222) != 0;
        perms.set_readonly(!writable);
        fs::set_permissions(path, perms)
    }
}

#[cfg(not(unix))]
fn build_file_times(timestamp: Option<UnixTimestamp>) -> std::io::Result<std::fs::FileTimes> {
    let t = match timestamp {
        Some(timestamp) => std::time::SystemTime::try_from(timestamp)
            .map_err(|error| std::io::Error::new(ErrorKind::InvalidInput, error))?,
        None => std::time::SystemTime::now(),
    };
    Ok(std::fs::FileTimes::new().set_accessed(t).set_modified(t))
}

/// Whether timestamp updates follow a symbolic link or update the link itself.
///
/// This immutable policy contains no Lisp values, handles, or mutator state.
/// It can be copied between threads and shared by concurrent callers; the
/// filesystem operation itself retains the platform's existing semantics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileTimeSymlinks {
    Follow,
    NoFollow,
}

static_assertions::assert_impl_all!(FileTimeSymlinks: Send, Sync);

impl From<Value> for FileTimeSymlinks {
    fn from(flag: Value) -> Self {
        if flag.is_nil() {
            Self::Follow
        } else {
            Self::NoFollow
        }
    }
}

fn set_file_times_path(
    path: &Path,
    timestamp: Option<UnixTimestamp>,
    symlinks: FileTimeSymlinks,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        };

        // GNU's w32 utimensat replacement requests metadata write access,
        // not GENERIC_WRITE (src/w32.c:5998-6034).  That distinction lets
        // `set-file-times' work on a read-only file without racing another
        // observer by temporarily changing its attributes.  OpenOptionsExt is
        // a safe wrapper around the same CreateFileW contract.
        let flags = match symlinks {
            FileTimeSymlinks::Follow => FILE_FLAG_BACKUP_SEMANTICS,
            FileTimeSymlinks::NoFollow => FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        };
        #[expect(
            clippy::disallowed_methods,
            reason = "GNU set-file-times on Windows: opens the user-named path for a FILE_WRITE_ATTRIBUTES metadata update; not an artifact publication."
        )]
        let file = fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(flags)
            .open(path)?;
        return file.set_times(build_file_times(timestamp)?);
    }

    #[cfg(unix)]
    {
        let c_path = path_to_cstring(path).map_err(|_| {
            std::io::Error::new(ErrorKind::InvalidInput, "embedded NUL in file name")
        })?;

        let mut ts = [
            libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
        ];
        if let Some(timestamp) = timestamp {
            let secs = timestamp.seconds();
            let nanos = timestamp.nanoseconds();
            ts[0].tv_sec = libc::time_t::try_from(secs)
                .map_err(|error| std::io::Error::new(ErrorKind::InvalidInput, error))?;
            ts[1].tv_sec = ts[0].tv_sec;
            ts[0].tv_nsec = nanos as libc::c_long;
            ts[1].tv_nsec = nanos as libc::c_long;
        } else {
            ts[0].tv_nsec = libc::UTIME_NOW as libc::c_long;
            ts[1].tv_nsec = libc::UTIME_NOW as libc::c_long;
        }
        // SAFETY: c_path is NUL-terminated, ts has two initialized entries,
        // and both borrowed arrays remain alive through the syscall.
        let result = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                ts.as_ptr(),
                match symlinks {
                    FileTimeSymlinks::Follow => 0,
                    FileTimeSymlinks::NoFollow => libc::AT_SYMLINK_NOFOLLOW,
                },
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        match symlinks {
            FileTimeSymlinks::Follow => {
                let file = fs::OpenOptions::new().write(true).open(path)?;
                file.set_times(build_file_times(timestamp)?)
            }
            FileTimeSymlinks::NoFollow => Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "nofollow set-file-times is unsupported on this platform",
            )),
        }
    }
}

#[cfg(feature = "test-support")]
pub fn delete_file_compat(filename: &str) -> Result<(), Flow> {
    match delete_file(filename) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(signal_file_io_path(err, "Deleting", filename)),
    }
}

fn delete_file_compat_path(path: &Path, path_value: Value) -> Result<(), Flow> {
    match unlink_file_path(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(signal_file_action_error_value(err, "Deleting", path_value)),
    }
}

/// `(access-file FILENAME STRING)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_access_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_access_file_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_access_file_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("access-file", &args, 2)?;
    expect_lisp_string_strict(&args[0])?;
    let expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    let resolved = expect_lisp_filename_string_strict(&expanded)?;
    // The STRING argument is a human-readable operation description (ASCII).
    let operation = expect_lisp_string_strict(&args[1])?;
    let operation = neovm_value::emacs_char::to_utf8_lossy(operation.as_bytes());
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "access-file",
        Some(&resolved),
        None,
        vec![Value::heap_string(resolved.clone()), args[1]],
    )? {
        return Ok(result);
    }
    let path = lisp_file_name_to_path_buf(&resolved);
    match access_file_path(&path) {
        Ok(_) => Ok(Value::NIL),
        Err(err) => Err(signal_file_action_error_value(err, &operation, args[0])),
    }
}

/// Context-aware variant of `file-exists-p` that resolves relative paths
/// against dynamic/default `default-directory`.
#[doc(hidden)]
#[inline]
pub fn builtin_file_exists_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_exists_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_file_exists_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-exists-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-exists-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_exists_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-readable-p FILENAME)` — resolves FILENAME against
/// dynamic/default `default-directory`.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_readable_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_readable_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_readable_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-readable-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-readable-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_readable_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-writable-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_writable_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_writable_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_writable_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-writable-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-writable-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_writable_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-accessible-directory-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_accessible_directory_p(
    eval: &mut Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_file_accessible_directory_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_accessible_directory_p_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("file-accessible-directory-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) =
        dispatch_expanded_file_handler(eval, "file-accessible-directory-p", &filename)?
    {
        return Ok(result);
    }
    Ok(Value::bool_val(file_accessible_directory_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-executable-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_executable_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_executable_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_executable_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-executable-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-executable-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_executable_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// GNU's `USE_ACL` is fixed when the C library is probed: macOS libSystem
/// provides the POSIX.1e entry points (`acl_get_file`, `acl_to_text`,
/// `acl_set_file`), while the Linux oracle reference GNU is built without
/// libacl and compiles the whole `#if USE_ACL` body out of `Ffile_acl`
/// (src/fileio.c:3541-3577) and `Fset_file_acl` (src/fileio.c:3597-3631).
/// The enum records which body this host's GNU reference has, so the no-ACL
/// branch is a property of the platform, not a silent stub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AclSupport {
    /// GNU's no-ACL build: arity only, then nil.
    Absent,
    /// macOS libSystem ACL calls, the `HAVE_ACL_SET_FILE` arm.
    Native,
}

const ACL_SUPPORT: AclSupport = if cfg!(target_vendor = "apple") {
    AclSupport::Native
} else {
    AclSupport::Absent
};

/// `(file-acl FILENAME)` — GNU `src/fileio.c:Ffile_acl`.
///
/// On a no-ACL build the function only has the DEFUN arity contract and then
/// returns nil: FILENAME is neither type-checked nor expanded and no file-name
/// handler runs.  A native-ACL build expands FILENAME first (so a non-string
/// signals `wrong-type-argument`), dispatches the file-name handler, then asks
/// the C library for the extended ACL and returns its textual form.
#[doc(hidden)]
pub(crate) fn builtin_file_acl(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-acl", &args, 1)?;
    if ACL_SUPPORT == AclSupport::Absent {
        return Ok(Value::NIL);
    }
    let filename = expect_lisp_string_strict(&args[0])?;
    let absname = expand_and_dir_to_file_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-acl", &absname)? {
        return Ok(result);
    }
    native_file_acl(&absname)
}

/// `(set-file-acl FILENAME ACL-STRING)` — GNU `src/fileio.c:Fset_file_acl`.
///
/// The no-ACL build returns nil after the arity check.  The native build
/// expands FILENAME (type-checking it), dispatches the handler, then converts
/// ACL-STRING to an ACL and applies it.
#[doc(hidden)]
pub(crate) fn builtin_set_file_acl(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-file-acl", &args, 2)?;
    if ACL_SUPPORT == AclSupport::Absent {
        return Ok(Value::NIL);
    }
    let filename = expect_lisp_string_strict(&args[0])?;
    // GNU uses `Fexpand_file_name`, not `expand_and_dir_to_file`, here.
    let absname = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "set-file-acl", &absname)? {
        return Ok(result);
    }
    native_set_file_acl(&absname, &args[1])
}

/// GNU `lib/acl-errno-valid.c:acl_errno_valid`: does ERRNUM mean the system
/// supports ACLs at all?  EBUSY/EINVAL/ENOSYS/ENOTSUP/EOPNOTSUPP describe a
/// mount or platform without ACLs; ENOENT joins them on Apple.
#[cfg(target_vendor = "apple")]
fn acl_errno_valid(errno: i32) -> bool {
    if matches!(
        errno,
        libc::EBUSY | libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP
    ) {
        return false;
    }
    if errno == libc::ENOENT {
        return false;
    }
    if libc::ENOTSUP != libc::EOPNOTSUPP && errno == libc::ENOTSUP {
        return false;
    }
    true
}

/// GNU `USE_ACL` is absent here, so the body is compile-time unreachable.
#[cfg(not(target_vendor = "apple"))]
fn native_file_acl(_filename: &LispString) -> EvalResult {
    Ok(Value::NIL)
}

#[cfg(not(target_vendor = "apple"))]
fn native_set_file_acl(_filename: &LispString, _acl_string: &Value) -> EvalResult {
    Ok(Value::NIL)
}

/// The Apple `HAVE_ACL_SET_FILE` arm of `Ffile_acl`.
///
/// macOS exposes extended (NFSv4-style) ACLs through `ACL_TYPE_EXTENDED`;
/// `acl_get_file` fails with ENOENT for a file that simply has no extended
/// entries, which GNU maps to nil.
#[cfg(target_vendor = "apple")]
fn native_file_acl(filename: &LispString) -> EvalResult {
    let encoded = acl_c_string(&lisp_file_name_to_path_buf(filename));
    // SAFETY: `encoded` is a valid C string; the returned ACL is freed below.
    let acl = unsafe { apple_acl::acl_get_file(encoded.as_ptr(), apple_acl::ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if errno == libc::ENOENT || errno == libc::ENOTDIR || !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Getting ACLs",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    let mut length: isize = 0;
    // SAFETY: `acl` is live; `length` is an out-parameter.
    let text = unsafe { apple_acl::acl_to_text(acl, &raw mut length) };
    if text.is_null() {
        let error = std::io::Error::last_os_error();
        // GNU captures errno before acl_free (src/fileio.c:3564-3568).
        unsafe { apple_acl::acl_free(acl) };
        return Err(get_file_errno_data(
            &error,
            "Getting ACLs",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    // SAFETY: acl_to_text returned a NUL-terminated buffer of `length` bytes;
    // it is copied before both allocations are freed.
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes().to_vec();
    unsafe {
        apple_acl::acl_free(text as *mut std::ffi::c_void);
        apple_acl::acl_free(acl);
    }
    Ok(Value::make_string(
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

/// The Apple `HAVE_ACL_SET_FILE` arm of `Fset_file_acl`.
#[cfg(target_vendor = "apple")]
fn native_set_file_acl(filename: &LispString, acl_string: &Value) -> EvalResult {
    let ValueKind::String = acl_string.kind() else {
        return Ok(Value::NIL);
    };
    let text = acl_string
        .as_lisp_string()
        .expect("ValueKind::String must carry LispString payload");
    let c_text = acl_c_string_bytes(text.as_bytes());
    // SAFETY: `c_text` is a valid C string.
    let acl = unsafe { apple_acl::acl_from_text(c_text.as_ptr()) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Converting ACL",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    let encoded = acl_c_string(&lisp_file_name_to_path_buf(filename));
    // SAFETY: both arguments are valid; the ACL is freed afterwards.
    let fail =
        unsafe { apple_acl::acl_set_file(encoded.as_ptr(), apple_acl::ACL_TYPE_ACCESS, acl) } != 0;
    unsafe { apple_acl::acl_free(acl) };
    if fail {
        // GNU reads errno after acl_free (src/fileio.c:3625-3628).
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Setting ACL",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    Ok(Value::T)
}

/// GNU passes `SSDATA (ENCODE_FILE (absname))` to the ACL calls: a C string,
/// so an embedded NUL ends the name.
#[cfg(target_vendor = "apple")]
fn acl_c_string(path: &Path) -> CString {
    acl_c_string_bytes(path.as_os_str().as_bytes())
}

#[cfg(target_vendor = "apple")]
fn acl_c_string_bytes(bytes: &[u8]) -> CString {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    CString::new(&bytes[..end]).expect("the prefix before a NUL contains no NUL")
}

/// The macOS libSystem ACL entry points GNU links through `-lacl` on other
/// systems; on Apple they live in libSystem.
#[cfg(target_vendor = "apple")]
mod apple_acl {
    use std::ffi::{c_char, c_int, c_void};

    /// `sys/acl.h`: extended ACL entries, the type GNU requests for
    /// `file-acl` (`HAVE_ACL_TYPE_EXTENDED`).
    pub(super) const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
    /// `sys/acl.h`: access ACL, the type GNU applies in `set-file-acl`.
    pub(super) const ACL_TYPE_ACCESS: c_int = 0x0000_0000;

    /// `acl_t` (`struct __acl *`).
    pub(super) type Acl = *mut c_void;

    unsafe extern "C" {
        pub(super) fn acl_get_file(path: *const c_char, acl_type: c_int) -> Acl;
        pub(super) fn acl_to_text(acl: Acl, len_p: *mut isize) -> *mut c_char;
        pub(super) fn acl_from_text(text: *const c_char) -> Acl;
        pub(super) fn acl_set_file(path: *const c_char, acl_type: c_int, acl: Acl) -> c_int;
        pub(super) fn acl_free(obj: *mut c_void) -> c_int;
    }
}

/// `(file-locked-p FILENAME)`
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[inline]
pub(crate) fn builtin_file_locked_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_locked_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_locked_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-locked-p", &args)? {
        return Ok(result);
    }
    expect_args("file-locked-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = resolve_filename_lisp_for_eval(eval, &filename);
    Ok(Value::bool_val(file_locked_p(&filename)))
}

/// `(file-selinux-context FILENAME)` — stub returning a four-element
/// nil list, matching GNU's "no SELinux on this system" shape.
#[doc(hidden)]
pub(crate) fn builtin_file_selinux_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-selinux-context", &args)? {
        return Ok(result);
    }
    expect_args("file-selinux-context", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let _filename = resolve_filename_lisp_for_eval(eval, &filename);
    Ok(Value::list(vec![
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]))
}

/// `(set-file-selinux-context FILENAME CONTEXT)` — set a file SELinux context,
/// or return nil when SELinux support is unavailable.
///
/// GNU `src/fileio.c:Fset_file_selinux_context` expands FILENAME and dispatches
/// file-name handlers before the `HAVE_LIBSELINUX` implementation block.  In a
/// no-SELinux build, native local files fall through to nil, but handlers still
/// observe the expanded filename and original context argument.
#[doc(hidden)]
pub(crate) fn builtin_set_file_selinux_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-file-selinux-context", &args, 2)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let absname = builtin_expand_file_name(eval, vec![Value::heap_string(filename), Value::NIL])?;
    let absname = expect_lisp_filename_string_strict(&absname)?;
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "set-file-selinux-context",
        Some(&absname),
        None,
        vec![Value::heap_string(absname.clone()), args[1]],
    )? {
        return Ok(result);
    }
    Ok(Value::NIL)
}

/// `(file-system-info FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_system_info(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_system_info_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_system_info_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "file-system-info", &args)? {
        return Ok(result);
    }
    expect_args("file-system-info", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = resolve_filename_lisp_for_eval(eval, &filename);
    let (total, free, avail) = file_system_info_path(&lisp_file_name_to_path_buf(&filename))
        .map_err(|err| {
            signal_file_action_error_value(
                err,
                "Getting file system info",
                Value::heap_string(filename),
            )
        })?;
    Ok(Value::list(vec![
        Value::fixnum(total),
        Value::fixnum(free),
        Value::fixnum(avail),
    ]))
}

/// `(file-directory-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_directory_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_directory_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_directory_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-directory-p", &args, 1)?;
    let filename = expand_and_dir_to_file_lisp_for_file_predicate(
        eval,
        &expect_lisp_string_strict(&args[0])?,
    )?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-directory-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_directory_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// Context-aware variant of `file-regular-p` that resolves relative paths
/// against dynamic/default `default-directory`.
/// `(file-regular-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_regular_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_regular_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_regular_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-regular-p", &args, 1)?;
    let filename = expand_and_dir_to_file_lisp_for_file_predicate(
        eval,
        &expect_lisp_string_strict(&args[0])?,
    )?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-regular-p", &filename)? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_regular_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-symlink-p FILENAME)`
///
/// Mirrors GNU `Ffile_symlink_p` (`src/fileio.c:3160`): returns the
/// link target as a string when FILENAME is a symbolic link, nil
/// otherwise. Previously this returned `Value::bool_val(...)` (audit
/// §10.3) which was a data-type bug — code that uses the result as a
/// path was always broken because it got `t` instead of a string.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_symlink_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_symlink_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_symlink_p_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("file-symlink-p", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let filename = expand_file_name_lisp_for_file_predicate(eval, &filename)?;
    if let Some(result) = dispatch_expanded_file_handler(eval, "file-symlink-p", &filename)? {
        return Ok(result);
    }
    Ok(match file_symlink_target_lisp(&filename) {
        Some(target) => Value::heap_string(target),
        None => Value::NIL,
    })
}

/// `(file-name-case-insensitive-p FILENAME)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_name_case_insensitive_p(
    eval: &mut Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_file_name_case_insensitive_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_name_case_insensitive_p_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("file-name-case-insensitive-p", &args, 1)?;
    expect_lisp_string_strict(&args[0])?;
    let expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    let filename = expect_lisp_filename_string_strict(&expanded)?;
    if let Some(result) =
        dispatch_expanded_file_handler(eval, "file-name-case-insensitive-p", &filename)?
    {
        return Ok(result);
    }
    Ok(Value::bool_val(file_name_case_insensitive_path(
        &lisp_file_name_to_path_buf(&filename),
    )))
}

/// `(file-newer-than-file-p FILE1 FILE2)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_newer_than_file_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_newer_than_file_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_newer_than_file_p_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("file-newer-than-file-p", &args, 2)?;
    let file1 = expand_and_dir_to_file_lisp_for_eval(eval, &expect_lisp_string_strict(&args[0])?);
    let file2 = expand_and_dir_to_file_lisp_for_eval(eval, &expect_lisp_string_strict(&args[1])?);
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "file-newer-than-file-p",
        Some(&file1),
        Some(&file2),
        vec![
            Value::heap_string(file1.clone()),
            Value::heap_string(file2.clone()),
        ],
    )? {
        return Ok(result);
    }
    Ok(Value::bool_val(file_newer_than_file_path(
        &lisp_file_name_to_path_buf(&file1),
        &lisp_file_name_to_path_buf(&file2),
    )))
}

/// `(file-modes FILENAME &optional FLAG)` — returns the file's
/// mode bits as an integer, or nil if FILENAME is missing.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_file_modes(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_file_modes_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_modes_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("file-modes", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("file-modes"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let filename = expect_lisp_string_strict(&args[0])?;
    let flag = args.get(1).copied().unwrap_or(Value::NIL);
    let nofollow = !flag.is_nil();
    let absname = expand_and_dir_to_file_lisp_for_file_predicate(eval, &filename)?;
    let operation = Value::symbol("file-modes");
    let handler = find_file_name_handler_lisp_for_eval(eval, &absname, operation);
    if !handler.is_nil() {
        return eval.funcall_general(handler, vec![operation, Value::heap_string(absname), flag]);
    }
    match file_modes_path(&lisp_file_name_to_path_buf(&absname), nofollow) {
        Some(mode) => Ok(Value::fixnum(mode as i64)),
        None => Ok(Value::NIL),
    }
}

/// `(set-file-modes FILENAME MODE &optional FLAG)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_set_file_modes(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_set_file_modes_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_set_file_modes_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("set-file-modes", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("set-file-modes"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let mode = expect_fixnum(&args[1])?;
    let flag = args.get(2).copied().unwrap_or(Value::NIL);
    let nofollow = !flag.is_nil();
    let expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    let absname = expect_lisp_filename_string_strict(&expanded)?;
    let operation = Value::symbol("set-file-modes");
    let handler = find_file_name_handler_lisp_for_eval(eval, &absname, operation);
    if !handler.is_nil() {
        return eval.funcall_general(
            handler,
            vec![operation, Value::heap_string(absname), args[1], flag],
        );
    }
    set_file_modes_path(&lisp_file_name_to_path_buf(&absname), mode, nofollow).map_err(|err| {
        signal_file_action_error_value(err, "Doing chmod", Value::heap_string(absname))
    })?;
    Ok(Value::NIL)
}

/// `(set-file-times FILENAME &optional TIME FLAG)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_set_file_times(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_set_file_times_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_set_file_times_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("set-file-times", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("set-file-times"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let symlinks = FileTimeSymlinks::from(args.get(2).copied().unwrap_or(Value::NIL));
    let timestamp_arg = args.get(1).copied().unwrap_or(Value::NIL);
    let flag_arg = args.get(2).copied().unwrap_or(Value::NIL);
    let timestamp = if !timestamp_arg.is_nil() {
        Some(parse_timestamp_arg(&timestamp_arg)?)
    } else {
        None
    };
    let filename = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    let filename = expect_lisp_filename_string_strict(&filename)?;
    let handler_args = vec![
        Value::heap_string(filename.clone()),
        timestamp_arg,
        flag_arg,
    ];
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "set-file-times",
        Some(&filename),
        None,
        handler_args,
    )? {
        return Ok(result);
    }
    set_file_times_path(&lisp_file_name_to_path_buf(&filename), timestamp, symlinks).map_err(
        |err| {
            signal_file_action_error_value(err, "Setting file times", Value::heap_string(filename))
        },
    )?;
    Ok(Value::T)
}

/// GNU `decode_buffer` (src/buffer.c): nil (or an omitted argument) means the
/// current buffer, anything else must be a live buffer.
///
/// This returns the decided [`neovm_edit::buffer::BufferId`] rather than merely
/// validating the argument: a validate-only signature lets a caller type-check
/// BUF and then silently operate on the current buffer instead, which is
/// exactly how `verify-visited-file-modtime` came to ignore its argument.
fn decode_buffer_arg_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    arg: Option<&Value>,
) -> Result<neovm_edit::buffer::BufferId, Flow> {
    let wrong_type = |bufferish: &Value| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), *bufferish],
        )
    };
    match arg {
        None => current_buffer_id_or_error(buffers),
        Some(bufferish) => match bufferish.kind() {
            ValueKind::Nil => current_buffer_id_or_error(buffers),
            ValueKind::Veclike(VecLikeType::Buffer) => bufferish
                .as_buffer_id()
                .filter(|id| buffers.get(*id).is_some())
                .ok_or_else(|| wrong_type(bufferish)),
            _ => Err(wrong_type(bufferish)),
        },
    }
}

fn validate_set_visited_file_modtime_arg(arg: &Value) -> Result<(), Flow> {
    match arg.kind() {
        // GNU Lisp uses `(set-visited-file-modtime 0)` via
        // `clear-visited-file-modtime` during `set-visited-file-name`
        // and `write-file`, so integer flags are valid inputs here.
        ValueKind::Fixnum(_) => Ok(()),
        ValueKind::String => Err(signal(
            "error",
            vec![Value::string("Invalid time specification")],
        )),
        ValueKind::Float | ValueKind::Cons => Ok(()),
        _ => Err(signal(
            "error",
            vec![Value::string("Invalid time specification")],
        )),
    }
}

/// `(visited-file-modtime)` — return the buffer's recorded modtime.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_visited_file_modtime(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_visited_file_modtime_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_visited_file_modtime_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("visited-file-modtime", &args, 0)?;
    let buf = eval
        .edit
        .buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    // GNU `Fvisited_file_modtime` is exactly
    // `buffer_visited_file_modtime (current_buffer)` (`src/fileio.c:6165-6175`),
    // the same function `record_first_change` stores in its `(t . TIME)` undo
    // entry -- so the two must stay one implementation or `primitive-undo`
    // could never match them.
    Ok(buf.visited_file_modtime_value())
}

/// `(verify-visited-file-modtime &optional BUFFER)` — check if file
/// on disk matches the buffer's recorded modtime.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_verify_visited_file_modtime(
    eval: &mut Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_verify_visited_file_modtime_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_verify_visited_file_modtime_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("verify-visited-file-modtime", &args, 1)?;
    // GNU fileio.c:6129 `decode_buffer (buf)`: BUF, not the current buffer,
    // is the one whose recorded modtime is compared.  filelock.c:605 passes
    // the buffer that visits the file being locked, which need not be current.
    let buffer_id = decode_buffer_arg_in_state(&eval.edit.buffers, args.first())?;
    let buf = eval
        .edit
        .buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let recorded = buf.visited_file_modtime();
    // GNU fileio.c:6135: `if (!STRINGP (BVAR (b, filename))) return Qt;` — a
    // buffer that visits no file always matches.
    let Some(file_name) = buf.file_name_lisp_string() else {
        return Ok(Value::T);
    };
    // GNU fileio.c:6136: `if (b->modtime.tv_nsec == UNKNOWN_MODTIME_NSECS)
    // return Qt;` — a buffer with no recorded time never complains.
    if recorded == VisitedFileModtime::Unknown {
        return Ok(Value::T);
    }
    // GNU fileio.c:6138-6143: the handler is asked BEFORE the stat, on the
    // buffer's own `BVAR (b, filename)` rather than an expanded copy, and its
    // answer is returned verbatim.  That order is what makes the primitive
    // usable at all for a remote buffer: the visited name is not a path on this
    // filesystem, so the `emacs_fstatat` below can only fail, and the buffer
    // would report "changed" from the moment it was visited.  TRAMP's own
    // answer is `tramp-handle-verify-visited-file-modtime`
    // (lisp/net/tramp.el:5938-5967), which compares the recorded time against
    // the REMOTE attributes with a two-second tolerance.
    let operation = Value::symbol("verify-visited-file-modtime");
    let handler = find_file_name_handler_lisp_for_eval(eval, file_name, operation);
    if !handler.is_nil() {
        return eval.funcall_general(handler, vec![operation, Value::make_buffer(buffer_id)]);
    }
    // Issue #131: encode the visited file name to its real OS path bytes via the
    // filesystem-boundary helper, not the PUA-sentinel storage string, so a
    // non-UTF-8 file name still stats the right file.
    let path = lisp_file_name_to_path_buf(file_name);
    // GNU fileio.c:6145-6148: the disk side is `get_stat_mtime` when the stat
    // succeeds and `time_error_value (errno)` when it does not — so a buffer
    // that recorded "this file does not exist" still matches while the file is
    // still missing, and stops matching the moment it appears.
    let (disk_modtime, disk_size) = match std::fs::metadata(&path) {
        Ok(meta) => {
            let modtime = match meta.modified() {
                Ok(mtime) => match UnixTimestamp::try_from(mtime) {
                    Ok(timestamp) => VisitedFileModtime::Known {
                        sec: timestamp.seconds(),
                        nsec: timestamp.nanoseconds() as i32,
                    },
                    Err(TimestampError::OutOfRange) => VisitedFileModtime::Unknown,
                },
                Err(_) => VisitedFileModtime::Unknown,
            };
            (modtime, Some(meta.len() as i64))
        }
        Err(err) => (VisitedFileModtime::from_open_error(&err), None),
    };
    // GNU fileio.c:6149-6153: `timespec_cmp (mtime, b->modtime) == 0
    // && (b->modtime_size < 0 || st.st_size == b->modtime_size)`.  An
    // unrecorded size means "do not check the size", not "the size is -1".
    let size_matches = match (buf.modtime_size(), disk_size) {
        (None, _) => true,
        (Some(recorded_size), Some(size)) => recorded_size == size,
        (Some(_), None) => false,
    };
    Ok(Value::bool(disk_modtime == recorded && size_matches))
}

/// `(set-visited-file-modtime &optional TIME-LIST)` — set buffer's
/// modtime from the file on disk or from explicit timestamp.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_set_visited_file_modtime(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_set_visited_file_modtime_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_set_visited_file_modtime_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("set-visited-file-modtime", &args, 1)?;

    if let Some(arg) = args.first()
        && !arg.is_nil()
    {
        // Explicit timestamp argument.
        validate_set_visited_file_modtime_arg(arg)?;
        // GNU `Fset_visited_file_modtime' (src/fileio.c:6188-6198): an integer
        // is a "flag", and the accepted flags are exactly the two values
        // `visited-file-modtime' can return that are not timestamps --
        // `check_integer_range (time_flag, -1, 0)` then
        // `make_timespec (0, UNKNOWN_MODTIME_NSECS - flag)`.  0 is the unknown
        // sentinel (this is how `clear-visited-file-modtime' works) and -1 is
        // "the visited file does not exist"; anything else is out of range.
        // Any other time form is decoded (including the 4-element
        // (HIGH LOW USEC PSEC) list) into one (sec, nsec) via
        // `lisp_time_argument', rather than taking elements 0 and 1 as raw
        // seconds and nanoseconds.
        let modtime = match arg.as_fixnum() {
            Some(flag) => VisitedFileModtime::from_lisp_flag(flag).ok_or_else(|| {
                signal(
                    LispCondition::ArgsOutOfRange,
                    vec![*arg, Value::fixnum(-1), Value::fixnum(0)],
                )
            })?,
            None => {
                let (sec, nsec) = crate::emacs_core::timefns::time_value_seconds_and_nanos(arg)?;
                VisitedFileModtime::Known {
                    sec,
                    nsec: nsec as i32,
                }
            }
        };
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        buf.set_visited_file_modtime(modtime);
        // GNU: `current_buffer->modtime_size = -1;` — an explicitly given time
        // says nothing about the file's size.
        buf.set_modtime_size(None);
        return Ok(Value::NIL);
    }

    // No arg — stat the visited file.  GNU (src/fileio.c:6202-6203) refuses
    // here rather than expanding a nil file name: an indirect buffer visits no
    // file of its own, and this error is half of the same change that made
    // `record_first_change' read the BASE buffer's modtime (Bug#56397).
    let current_buffer_is_indirect = eval
        .edit
        .buffers
        .current_buffer()
        .is_some_and(|buf| buf.base_buffer().is_some());
    if current_buffer_is_indirect {
        return Err(signal(
            "error",
            vec![Value::string(
                "An indirect buffer does not have a visited file",
            )],
        ));
    }
    let file_name = eval
        .edit
        .buffers
        .current_buffer()
        .and_then(|b| b.file_name_lisp_string());
    let Some(file_name) = file_name else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), Value::NIL],
        ));
    };
    // GNU fileio.c:6209-6216: expand the buffer's file name, then ask the
    // handler BEFORE stat'ing, and return its answer -- "the handler can find
    // the file name the same way we did".  This is the writing half of the same
    // rule `verify-visited-file-modtime` obeys above, and a remote buffer needs
    // both: only the handler can reach the file, so without this the buffer
    // keeps whatever `insert-file-contents` left it -- here the wall clock at
    // visit time.  The gap between that and the file's own mtime grows with
    // however long the connection took to open, and once it exceeds TRAMP's
    // two-second tolerance (lisp/net/tramp.el:5962) the buffer reports
    // "changed" and the first edit dies in
    // `ask-user-about-supersession-threat`.
    let expanded = builtin_expand_file_name(
        eval,
        vec![Value::heap_string(file_name.clone()), Value::NIL],
    )?;
    let expanded = expect_lisp_filename_string_strict(&expanded)?;
    let operation = Value::symbol("set-visited-file-modtime");
    let handler = find_file_name_handler_lisp_for_eval(eval, &expanded, operation);
    if !handler.is_nil() {
        return eval.funcall_general(handler, vec![operation, Value::NIL]);
    }
    let path = lisp_file_name_to_path_buf(&expanded);
    if let Ok(meta) = std::fs::metadata(&path) {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        if let Ok(mtime) = meta.modified()
            && let Some(timestamp) = representable_file_timestamp(mtime)
        {
            buf.set_visited_file_modtime(VisitedFileModtime::Known {
                sec: timestamp.seconds(),
                nsec: timestamp.nanoseconds() as i32,
            });
            buf.set_modtime_size(Some(meta.len() as i64));
        }
    }
    Ok(Value::NIL)
}

/// (set-default-file-modes MODE) -> nil
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_set_default_file_modes(args: Vec<Value>) -> EvalResult {
    builtin_set_default_file_modes_slice(&args)
}

#[doc(hidden)]
pub(crate) fn builtin_set_default_file_modes_slice(args: &[Value]) -> EvalResult {
    expect_args("set-default-file-modes", &args, 1)?;
    init_default_file_mode_mask();
    let mode = expect_fixnum(&args[0])?;
    let new_mask = (!mode) & 0o777;
    #[cfg(unix)]
    unsafe {
        libc::umask(new_mask as libc::mode_t);
    }
    DEFAULT_FILE_MODE_MASK.store(new_mask as u32, Ordering::Relaxed);
    Ok(Value::NIL)
}

/// (default-file-modes) -> integer
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_default_file_modes(args: Vec<Value>) -> EvalResult {
    builtin_default_file_modes_slice(&args)
}

#[doc(hidden)]
pub(crate) fn builtin_default_file_modes_slice(args: &[Value]) -> EvalResult {
    expect_args("default-file-modes", &args, 0)?;
    init_default_file_mode_mask();
    let mask = DEFAULT_FILE_MODE_MASK.load(Ordering::Relaxed) as i64;
    Ok(Value::fixnum((!mask) & 0o777))
}

/// Context-aware variant of `delete-file` that resolves relative paths
/// against dynamic/default `default-directory`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_delete_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("delete-file", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("delete-file"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    expect_lisp_string_strict(&args[0])?;
    let resolved = match expand_file_operation(eval, "delete-file", &args, 2)? {
        ExpandedFileOperation::Handled(result) => return Ok(result),
        ExpandedFileOperation::Local { expanded_filename } => {
            expect_lisp_filename_string_strict(&expanded_filename)?
        }
    };
    delete_file_compat_path(
        &lisp_file_name_to_path_buf(&resolved),
        Value::heap_string(resolved),
    )?;
    Ok(Value::NIL)
}

/// `(delete-file-internal FILENAME)` — internal primitive used by
/// the elisp `delete-file` wrapper.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_delete_file_internal(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_delete_file_internal_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_delete_file_internal_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "delete-file", &args)? {
        return Ok(result);
    }
    expect_args("delete-file-internal", &args, 1)?;
    let filename = expect_lisp_string_strict(&args[0])?;
    let resolved = resolve_filename_lisp_for_eval(eval, &filename);
    delete_file_compat_path(
        &lisp_file_name_to_path_buf(&resolved),
        Value::heap_string(resolved),
    )?;
    Ok(Value::NIL)
}

/// `(delete-directory-internal DIRECTORY)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_delete_directory_internal(
    eval: &mut Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_delete_directory_internal_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_delete_directory_internal_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("delete-directory-internal", &args, 1)?;
    let directory = expect_lisp_string_strict(&args[0])?;
    let resolved = lisp_directory_file_name(&resolve_filename_lisp_for_eval(eval, &directory));
    fs::remove_dir(lisp_file_name_to_path_buf(&resolved)).map_err(|err| {
        signal_file_action_error_value(err, "Removing directory", Value::heap_string(resolved))
    })?;
    Ok(Value::NIL)
}

/// Context-aware variant of `delete-directory` that resolves relative paths
/// against dynamic/default `default-directory`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_delete_directory(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "delete-directory", &args)? {
        return Ok(result);
    }
    expect_min_args("delete-directory", &args, 1)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("delete-directory"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let directory = expect_lisp_string_strict(&args[0])?;
    let directory = lisp_directory_file_name(&resolve_filename_lisp_for_eval(eval, &directory));
    let recursive = args.get(1).is_some_and(|value| value.is_truthy());
    let result = if recursive {
        fs::remove_dir_all(lisp_file_name_to_path_buf(&directory))
    } else {
        fs::remove_dir(lisp_file_name_to_path_buf(&directory))
    };
    result.map_err(|err| {
        signal_file_action_error_value(err, "Removing directory", Value::heap_string(directory))
    })?;
    Ok(Value::NIL)
}

/// One `symlink` attempt. `Ok(())` is GNU's zero return. `Err` is the POSIX
/// errno GNU would leave in `errno`, including Windows codes already mapped
/// by `w32::filesystem::symlink` (`src/w32.c:6190-6220`).
#[cfg(unix)]
fn symlink_errno_attempt(
    target: &LispString,
    link_path: &Path,
) -> Result<(), crate::emacs_core::errno::Errno> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU make-temp-file primitive: creates the private temp file the caller named, with GNU semantics; not the artifact publication seam."
    )]
    std::os::unix::fs::symlink(lisp_file_name_to_path_buf(target), link_path)
        .map_err(|err| crate::emacs_core::errno::Errno::from_io(&err))
}

#[cfg(windows)]
fn symlink_errno_attempt(
    target: &LispString,
    link_path: &Path,
) -> Result<(), crate::emacs_core::errno::Errno> {
    let target_str = neovm_value::emacs_char::to_utf8_lossy(target.as_bytes());
    crate::emacs_core::w32::filesystem::symlink(&target_str, link_path)
        .map_err(crate::emacs_core::errno::Errno::new)
}

/// `(make-symbolic-link TARGET LINKNAME &optional OK-IF-EXISTS)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_make_symbolic_link(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_make_symbolic_link_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_make_symbolic_link_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("make-symbolic-link", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-symbolic-link"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let mut target = expect_lisp_string_strict(&args[0])?;
    if matches!(
        args.get(2).map(|value| value.kind()),
        Some(ValueKind::Fixnum(_))
    ) {
        if lisp_file_name_is_ascii_text(&target, b"~") || target.as_bytes().starts_with(b"~/") {
            target = expand_file_name_lisp(&target, None);
        } else if let Some(stripped) = lisp_string_strip_ascii_prefix(&target, b"/:") {
            target = stripped;
        }
    }
    let linkname_arg = expect_lisp_string_strict(&args[1])?;
    let linkname = expand_cp_target_lisp_for_eval(eval, &target, &linkname_arg);
    let handler_args = vec![
        Value::heap_string(target.clone()),
        Value::heap_string(linkname.clone()),
        args.optional(2).unwrap_or(Value::NIL),
    ];
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "make-symbolic-link",
        None,
        Some(&linkname),
        handler_args,
    )? {
        return Ok(result);
    }
    // GNU `Fmake_symbolic_link` (`src/fileio.c:2951-2963`): EEXIST with nil or a
    // fixnum calls `barf_or_query_if_file_exists(linkname, true, "make it a
    // link", FIXNUMP, false)`. Nil signals
    // `(file-already-exists "File already exists" LINKNAME)` and does not
    // return (`src/fileio.c:2210-2212`). A fixnum asks `yes-or-no-p`. `t`
    // skips that call. The caller then `emacs_unlink` (result ignored),
    // retries, and on failure `report_file_error`, whose EEXIST data is
    // `(file-already-exists STRERROR TARGET LINKNAME)` (`src/fileio.c:265-275`).
    // Windows produces EEXIST when `CreateSymbolicLinkW` fails and privilege
    // restore leaves `ERROR_SUCCESS` (`src/w32.c:1240-1242`, then `6188-6196`).
    let ok_arg = args.get(2).copied().unwrap_or(Value::NIL);
    let interactive = matches!(ok_arg.kind(), ValueKind::Fixnum(_));
    let link_path = lisp_file_name_to_path_buf(&linkname);

    #[cfg(any(unix, windows))]
    {
        let report = |errno| {
            get_file_errno_data_from_errno(
                errno,
                "Making symbolic link",
                vec![
                    Value::heap_string(target.clone()),
                    Value::heap_string(linkname.clone()),
                ],
            )
        };
        match symlink_errno_attempt(&target, &link_path) {
            Ok(()) => Ok(Value::NIL),
            Err(err) if err.get() == libc::EEXIST => {
                if ok_arg.is_nil() || interactive {
                    barf_or_query_if_file_exists(
                        eval,
                        &linkname,
                        true,
                        "make it a link",
                        interactive,
                        false,
                    )?;
                }
                let _ = unlink_file_path(&link_path);
                match symlink_errno_attempt(&target, &link_path) {
                    Ok(()) => Ok(Value::NIL),
                    Err(err) => Err(report(err)),
                }
            }
            Err(err) => Err(report(err)),
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, linkname, ok_arg, interactive, link_path);
        Err(signal(
            LispCondition::FileError,
            vec![Value::string(
                "Symbolic links are unsupported on this platform",
            )],
        ))
    }
}

/// `(rename-file FROM TO &optional OK-IF-EXISTS)`
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg(any(test, feature = "test-support"))]
#[inline]
pub(crate) fn builtin_rename_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_rename_file_slice(eval, &args)
}

pub(crate) fn builtin_rename_file_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("rename-file", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("rename-file"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    // GNU `Frename_file` expands FROM, applies `directory-file-name` to it (both
    // dispatch their magic handlers), then expands NEWNAME, before the
    // rename-file handler. Keep `from_dfn` and original arguments rooted while
    // later file-name handlers may run arbitrary Lisp and collect garbage.
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    for value in args {
        eval.push_specpdl_root(*value);
    }
    let from_expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    eval.push_specpdl_root(from_expanded);
    let from = resolve_filename_lisp_for_eval(eval, &expect_lisp_string_strict(&from_expanded)?);
    let from_dfn = builtin_directory_file_name(eval, vec![Value::heap_string(from.clone())])?;
    eval.push_specpdl_root(from_dfn);
    let to_expanded = builtin_expand_file_name(eval, vec![args[1], Value::NIL])?;
    eval.push_specpdl_root(to_expanded);
    let to = expand_cp_target_lisp_for_eval(
        eval,
        &expect_lisp_string_strict(&from_dfn)?,
        &expect_lisp_string_strict(&to_expanded)?,
    );
    let mut handler_args = Vec::with_capacity(3);
    handler_args.push(Value::heap_string(from.clone()));
    handler_args.push(Value::heap_string(to.clone()));
    if let Some(extra) = args.get(2) {
        handler_args.push(*extra);
    }
    // rename-file arity 3 (FILE NEWNAME OK-IF-ALREADY-EXISTS).
    while handler_args.len() < 3 {
        handler_args.push(Value::NIL);
    }
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "rename-file",
        Some(&from),
        Some(&to),
        handler_args,
    )? {
        return Ok(result);
    }
    let ok_if_exists = args.get(2).is_some_and(|value| value.is_truthy());
    let to_path = lisp_file_name_to_path_buf(&to);
    if fs::symlink_metadata(&to_path).is_ok() && !ok_if_exists {
        return Err(signal_existing_path_value(
            &to_path,
            Value::heap_string(to.clone()),
        ));
    }
    let from_path = lisp_file_name_to_path_buf(&from);
    rename_path_with_cross_device_fallback(&from_path, &to_path, ok_if_exists, |from, to| {
        #[expect(clippy::disallowed_methods, reason = "Elisp `rename-file` primitive. GNU moves the path the user named; it is not the publication seam.")]
        fs::rename(from, to)
    })
    .map_err(|err| {
        signal_file_action_error_pair_values(
            err,
            "Renaming",
            Value::heap_string(from),
            Value::heap_string(to),
        )
    })?;
    Ok(Value::NIL)
}

/// Timestamp behavior requested by `copy-file`'s KEEP-TIME argument.
///
/// Keeping this as policy rather than a platform boolean prevents the native
/// copy primitive from silently deciding Lisp semantics.  In particular,
/// Windows CopyFileW preserves modification times by default while Unix copy
/// loops do not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyTimestampPolicy {
    Refresh,
    Preserve,
}

impl CopyTimestampPolicy {
    fn from_keep_time(value: Option<&Value>) -> Self {
        if value.is_some_and(|value| value.is_truthy()) {
            Self::Preserve
        } else {
            Self::Refresh
        }
    }

    fn apply(self, source: &fs::Metadata, destination: &Path) -> std::io::Result<()> {
        std::cfg_select! {
            windows => {
                let _ = source;
                match self {
                    // CopyFileW already preserves the source modification time.
                    Self::Preserve => Ok(()),
                    // GNU w32_copy_file explicitly counters CopyFileW's default
                    // when KEEP-TIME is nil (src/w32.c:6982-7029).
                    Self::Refresh => {
                        set_file_times_path(destination, None, FileTimeSymlinks::Follow)
                    }
                }
            }
            _ => {
                match self {
                    // Writing the destination naturally refreshes its mtime.
                    Self::Refresh => Ok(()),
                    Self::Preserve => {
                        let times = fs::FileTimes::new()
                            .set_accessed(source.accessed()?)
                            .set_modified(source.modified()?);
                        fs::File::open(destination)?.set_times(times)
                    }
                }
            }
        }
    }
}

/// `(copy-file FROM TO &optional OK-IF-EXISTS KEEP-TIME PRESERVE-UID-GID PRESERVE-PERMISSIONS)`
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg(any(test, feature = "test-support"))]
#[inline]
pub(crate) fn builtin_copy_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_copy_file_slice(eval, &args)
}

pub(crate) fn builtin_copy_file_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("copy-file", &args, 2)?;
    if args.len() > 6 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("copy-file"), Value::fixnum(args.len() as i64)],
        ));
    }
    // GNU `Fcopy_file` runs `Fexpand_file_name` on both FROM and TO first,
    // dispatching the expand-file-name magic handler before the copy-file one.
    // Root `from_expanded` and input arguments so a handler on TO cannot
    // reclaim them during GC.
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    for value in args {
        eval.push_specpdl_root(*value);
    }
    let from_expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    eval.push_specpdl_root(from_expanded);
    let to_expanded = builtin_expand_file_name(eval, vec![args[1], Value::NIL])?;
    eval.push_specpdl_root(to_expanded);
    let from = resolve_filename_lisp_for_eval(eval, &expect_lisp_string_strict(&from_expanded)?);
    let to = expand_cp_target_lisp_for_eval(eval, &from, &expect_lisp_string_strict(&to_expanded)?);
    let mut handler_args = Vec::with_capacity(6);
    handler_args.push(Value::heap_string(from.clone()));
    handler_args.push(Value::heap_string(to.clone()));
    handler_args.extend_from_slice(&args[2..]);
    // copy-file arity 6 (FROM TO OK-IF-EXISTS KEEP-TIME PRESERVE-UID-GID PRESERVE-PERMISSIONS).
    while handler_args.len() < 6 {
        handler_args.push(Value::NIL);
    }
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "copy-file",
        Some(&from),
        Some(&to),
        handler_args,
    )? {
        return Ok(result);
    }
    let ok_if_exists = args.get(2).is_some_and(|value| value.is_truthy());
    let timestamp_policy = CopyTimestampPolicy::from_keep_time(args.get(3));
    let from_path = lisp_file_name_to_path_buf(&from);
    let to_path = lisp_file_name_to_path_buf(&to);

    // GNU opens the input first; a failure here is reported as
    // `report_file_error ("Opening input file", file)` — only the source
    // filename, before the destination is even considered (fileio.c:2346).
    let from_meta = fs::metadata(&from_path).map_err(|err| {
        signal_file_action_error_value(err, "Opening input file", Value::heap_string(from.clone()))
    })?;

    let dest_exists = fs::symlink_metadata(&to_path).is_ok();
    if dest_exists && !ok_if_exists {
        return Err(signal_existing_path_value(
            &to_path,
            Value::heap_string(to.clone()),
        ));
    }

    // GNU's `already_exists` path: after reopening the destination it compares
    // the input/output `st_dev`+`st_ino` and, when equal, signals
    // `report_file_errno ("Input and output files are the same",
    //  list2 (file, newname), 0)` — errno 0, so the message text is the
    // platform C library's `strerror (0)` (fileio.c:2396-2403), not a fixed
    // string.
    #[cfg(unix)]
    if dest_exists {
        use std::os::unix::fs::MetadataExt;
        if let Ok(to_meta) = fs::metadata(&to_path)
            && from_meta.dev() == to_meta.dev()
            && from_meta.ino() == to_meta.ino()
        {
            return Err(get_file_errno_data_from_errno(
                crate::emacs_core::errno::Errno::new(0),
                "Input and output files are the same",
                vec![
                    Value::heap_string(from.clone()),
                    Value::heap_string(to.clone()),
                ],
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = &from_meta;

    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    fs::copy(&from_path, &to_path).map_err(|err| {
        signal_file_action_error_pair_values(
            err,
            "Copying",
            Value::heap_string(from.clone()),
            Value::heap_string(to.clone()),
        )
    })?;
    timestamp_policy.apply(&from_meta, &to_path).map_err(|_| {
        signal(
            LispCondition::FileDateError,
            vec![
                Value::string("Cannot set file date"),
                Value::heap_string(to),
            ],
        )
    })?;
    Ok(Value::NIL)
}

/// `(add-name-to-file OLDNAME NEWNAME &optional OK-IF-EXISTS)`
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg(any(test, feature = "test-support"))]
#[inline]
pub(crate) fn builtin_add_name_to_file(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_add_name_to_file_slice(eval, &args)
}

pub(crate) fn builtin_add_name_to_file_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("add-name-to-file", &args, 2)?;
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("add-name-to-file"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let oldname = resolve_filename_lisp_for_eval(eval, &expect_lisp_string_strict(&args[0])?);
    let newname =
        expand_cp_target_lisp_for_eval(eval, &oldname, &expect_lisp_string_strict(&args[1])?);
    let handler_args = vec![
        Value::heap_string(oldname.clone()),
        Value::heap_string(newname.clone()),
        args.optional(2).unwrap_or(Value::NIL),
    ];
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "add-name-to-file",
        Some(&oldname),
        Some(&newname),
        handler_args,
    )? {
        return Ok(result);
    }
    let ok_if_exists = args.get(2).is_some_and(|value| value.is_truthy());
    let newname_path = lisp_file_name_to_path_buf(&newname);
    if fs::symlink_metadata(&newname_path).is_ok() {
        if !ok_if_exists {
            return Err(signal_existing_path_value(
                &newname_path,
                Value::heap_string(newname.clone()),
            ));
        }
        fs::remove_file(&newname_path).map_err(|err| {
            signal_file_action_error_value(
                err,
                "Removing old name",
                Value::heap_string(newname.clone()),
            )
        })?;
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "direct fn in builtin_add_name_to_file: run-owned diagnostic, cache, fixture, or lock data, not a shipped artifact."
    )]
    fs::hard_link(lisp_file_name_to_path_buf(&oldname), &newname_path).map_err(|err| {
        signal_file_action_error_pair_values(
            err,
            "Adding new name",
            Value::heap_string(oldname),
            Value::heap_string(newname),
        )
    })?;
    Ok(Value::NIL)
}

/// `(make-directory-internal DIRECTORY)` — internal primitive for the
/// elisp `make-directory` wrapper. GNU dispatches the handler at the
/// `make-directory` level via Qmake_directory; we mirror that so
/// callers that go through the internal entry point still see the
/// handler.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_make_directory_internal(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_make_directory_internal_slice(eval, &args)
}

pub(crate) fn builtin_make_directory_internal_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    if let Some(result) = dispatch_file_handler(eval, "make-directory", &args)? {
        return Ok(result);
    }
    expect_args("make-directory-internal", &args, 1)?;
    let dir = expect_lisp_string_strict(&args[0])?;
    let resolved = resolve_filename_lisp_for_eval(eval, &dir);
    let path = lisp_file_name_to_path_buf(&resolved);
    let created = {
        // GNU passes `0777 & ~auto_saving_dir_umask` to mkdir; the umask is
        // the owner slab's `native_fileio_dir_umask`, zero outside the
        // list-file directory-creation window.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mode = 0o777 & !eval.auto_saving_dir_umask();
            std::fs::DirBuilder::new().mode(mode).create(&path)
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&path)
        }
    };
    created.map_err(|e| {
        signal_file_action_error_value(e, "Creating directory", Value::heap_string(resolved))
    })?;
    Ok(Value::NIL)
}

/// `(find-file-name-handler FILENAME OPERATION)` — public elisp
/// surface for the [`find_file_name_handler`] dispatch helper.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_find_file_name_handler(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_find_file_name_handler_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_find_file_name_handler_slice(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("find-file-name-handler", &args, 2)?;
    let filename = match args[0].kind() {
        ValueKind::String => args[0]
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload"),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            ));
        }
    };
    let operation = args[1];
    Ok(find_file_name_handler_lisp_for_eval(
        eval, filename, operation,
    ))
}

/// The symbols `find-file-name-handler` consults on every call -- once per
/// `exec-path` directory in each `call-process` -- interned once. They are
/// core symbols, so their ids are stable across a pdump load.
struct FileNameHandlerSymbols {
    handler_alist: neovm_value::intern::SymId,
    inhibit_operation: neovm_value::intern::SymId,
    inhibit_handlers: neovm_value::intern::SymId,
    operations: neovm_value::intern::SymId,
}

fn file_name_handler_symbols() -> &'static FileNameHandlerSymbols {
    static SYMS: std::sync::OnceLock<FileNameHandlerSymbols> = std::sync::OnceLock::new();
    SYMS.get_or_init(|| FileNameHandlerSymbols {
        handler_alist: intern("file-name-handler-alist"),
        inhibit_operation: intern("inhibit-file-name-operation"),
        inhibit_handlers: intern("inhibit-file-name-handlers"),
        operations: intern("operations"),
    })
}

/// Walk `file-name-handler-alist` looking for a handler matching FILENAME
/// for OPERATION. Mirrors GNU `Ffind_file_name_handler`
/// (`src/fileio.c:371`).
///
/// The alist is a list of `(REGEXP . HANDLER)` cons cells. For each
/// matching entry the highest match position wins (using `>` not `>=`,
/// so the *first* match at any given position is preferred). When
/// `OPERATION` equals `inhibit-file-name-operation`, handlers listed
/// in `inhibit-file-name-handlers` are skipped — that is how a handler
/// can call standard primitives without recursing into itself.
///
/// If a handler symbol carries a non-nil `'operations` property, the
/// handler is only used when `OPERATION` is in that list. This lets
/// handlers declare a restricted operation set without writing
/// trampolines for everything else.
///
/// The three variables are read as GNU reads its C variables: the dynamic
/// value, never a lexical binding of the same name.
#[doc(hidden)]
pub fn find_file_name_handler_lisp_for_eval(
    eval: &Context,
    filename: &neovm_value::heap_types::LispString,
    operation: Value,
) -> Value {
    find_file_name_handler_lisp_with_values(
        eval.variables(),
        &eval.edit.buffers,
        neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax::for_current_buffer(eval),
        filename,
        operation,
        eval.special_variable_value_by_id(file_name_handler_symbols().handler_alist),
        eval.special_variable_value_by_id(file_name_handler_symbols().inhibit_operation),
        eval.special_variable_value_by_id(file_name_handler_symbols().inhibit_handlers),
    )
}

#[allow(clippy::too_many_arguments)] // match-time state stays explicit at the GNU-regexp boundary
fn find_file_name_handler_lisp_with_values(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    syntax: neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax,
    filename: &neovm_value::heap_types::LispString,
    operation: Value,
    handler_alist: Option<Value>,
    inhibit_operation: Option<Value>,
    inhibit_handlers: Option<Value>,
) -> Value {
    let obarray = vars.obarray();
    // Read the alist. If unbound or non-list, no handlers apply.
    let alist = match handler_alist {
        Some(v) if v.is_cons() => v,
        _ => return Value::NIL,
    };
    // Compute the inhibit list lazily — only consulted when operation
    // matches inhibit-file-name-operation. GNU's test is a bare `EQ`, so a
    // nil OPERATION is inhibited while the variable is nil too.
    let mut inhibited: Option<Value> = None;
    if let Some(inh_op) = inhibit_operation
        && neovm_value::value::eq_value(&inh_op, &operation)
    {
        inhibited = inhibit_handlers;
    }

    // Walk the alist exactly like GNU's loop, picking the entry with
    // the strictly-greatest match position.
    let mut best: Value = Value::NIL;
    let mut best_pos: Option<neovm_edit::buffer::EmacsBytePos> = None;
    let mut cursor = alist;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if !entry.is_cons() {
            continue;
        }
        let regexp_val = entry.cons_car();
        let handler = entry.cons_cdr();
        let Some(regexp) = regexp_val.as_lisp_string() else {
            continue;
        };

        // If the handler is a symbol with a non-nil `operations`
        // property, restrict to listed operations. Mirrors GNU's
        // `Fget (handler, Qoperations)` check at fileio.c:409.
        if let Some(handler_sym) = handler.as_bare_symbol_id() {
            let ops_sym = file_name_handler_symbols().operations;
            if let Some(ops) = obarray
                .get_property_id(handler_sym, ops_sym)
                .filter(|v| !v.is_nil())
            {
                let mut op_cursor = ops;
                let mut found = false;
                while op_cursor.is_cons() {
                    if neovm_value::value::eq_value(&op_cursor.cons_car(), &operation) {
                        found = true;
                        break;
                    }
                    op_cursor = op_cursor.cons_cdr();
                }
                if !found {
                    continue;
                }
            }
        }

        // Match the regexp against the filename. GNU `fast_string_match_internal`
        // matches the string by pointer and publishes no match registers, so
        // this borrows the filename instead of copying it into an owned
        // `SearchedString` for every handler entry.
        let match_pos = match syntax.search_start(vars, buffers, regexp, filename, 0, false) {
            Ok(Some(byte_start)) => byte_start,
            _ => continue,
        };

        if best_pos.is_none_or(|best| match_pos > best) {
            // Skip if this handler is inhibited for the current operation.
            if let Some(inh) = inhibited {
                let mut inh_cursor = inh;
                let mut skip = false;
                while inh_cursor.is_cons() {
                    if neovm_value::value::eq_value(&inh_cursor.cons_car(), &handler) {
                        skip = true;
                        break;
                    }
                    inh_cursor = inh_cursor.cons_cdr();
                }
                if skip {
                    continue;
                }
            }
            best = handler;
            best_pos = Some(match_pos);
        }
    }
    best
}

/// Convenience for builtins that have an `eval` context. Looks up a
/// handler for `(filename, operation)` and, if one is installed,
/// invokes it as `(funcall handler operation arg1 arg2 ...)` and
/// returns the result wrapped in `Some`. Returns `None` if no handler
/// matched, in which case the caller should fall back to its native
/// implementation.
///
/// `operation_name` is the symbol the handler will receive as its
/// first argument (e.g. `"file-exists-p"`). It must match the GNU
/// operation symbol exactly.
#[doc(hidden)]
pub fn dispatch_file_handler(
    eval: &mut Context,
    operation_name: &str,
    args: &[Value],
) -> Result<Option<Value>, neovm_value::error::Flow> {
    // Every operation we wire up takes the filename in args[0]. Two-
    // argument file ops (copy-file, rename-file, add-name-to-file,
    // make-symbolic-link) need to consult the handler for *both*
    // names; those have a separate helper below.
    let Some(first) = args.first() else {
        return Ok(None);
    };
    let Some(filename) = eval.lisp_string(*first) else {
        return Ok(None);
    };
    let operation_sym = Value::from_sym_id(intern(operation_name));
    let handler = find_file_name_handler_lisp_for_eval(eval, filename, operation_sym);
    if handler.is_nil() {
        return Ok(None);
    }
    // Build (operation arg1 arg2 ...) and funcall the handler.
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.push(operation_sym);
    call_args.extend_from_slice(args);
    let result = eval.funcall_general(handler, call_args)?;
    Ok(Some(result))
}

/// Result of GNU's expand-then-dispatch preamble for a single-filename file
/// operation.  The local arm owns the expanded filename so a caller cannot
/// accidentally resume with its original, unresolved argument after handler
/// lookup says no.
#[doc(hidden)]
pub enum ExpandedFileOperation {
    Handled(Value),
    Local { expanded_filename: Value },
}

/// Mirror GNU's per-operation preamble: run `Fexpand_file_name` first (which
/// can dispatch the expand-file-name magic handler), then invoke the operation
/// handler with the expanded name and its full DEFUN arglist padded to `arity`.
#[doc(hidden)]
pub fn expand_file_operation(
    eval: &mut Context,
    operation_name: &str,
    args: &[Value],
    arity: usize,
) -> Result<ExpandedFileOperation, neovm_value::error::Flow> {
    let first = args
        .first()
        .expect("file operation arity must be validated before expansion");
    debug_assert!(first.as_lisp_string().is_some());
    let expanded = builtin_expand_file_name(eval, vec![*first, Value::NIL])?;
    let mut call = Vec::with_capacity(arity.max(args.len()));
    call.push(expanded);
    call.extend_from_slice(&args[1..]);
    while call.len() < arity {
        call.push(Value::NIL);
    }
    Ok(
        if let Some(result) = dispatch_file_handler(eval, operation_name, &call)? {
            ExpandedFileOperation::Handled(result)
        } else {
            ExpandedFileOperation::Local {
                expanded_filename: expanded,
            }
        },
    )
}

/// `(directory-files DIRECTORY &optional FULL MATCH NOSORT COUNT)`
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_directory_files(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_directory_files_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_directory_files_slice(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("directory-files", &args, 1)?;
    if args.len() > 5 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("directory-files"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    expect_lisp_string_strict(&args[0])?;
    let dir = match expand_file_operation(eval, "directory-files", &args, 5)? {
        ExpandedFileOperation::Handled(result) => return Ok(result),
        ExpandedFileOperation::Local { expanded_filename } => {
            expect_lisp_filename_string_strict(&expanded_filename)?
        }
    };
    let full = args.get(1).is_some_and(|v| v.is_truthy());
    let match_pattern = if let Some(val) = args.get(2) {
        if val.is_truthy() {
            Some(expect_lisp_string_strict(val)?)
        } else {
            None
        }
    } else {
        None
    };
    let nosort = args.get(3).is_some_and(|v| v.is_truthy());
    let count = if let Some(val) = args.get(4) {
        match val.kind() {
            ValueKind::Nil => None,
            ValueKind::Fixnum(n) if n >= 0 => Some(n as usize),
            _other => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("wholenump"), *val],
                ));
            }
        }
    } else {
        None
    };

    let syntax =
        neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax::for_current_buffer(eval);
    let files = directory_files_with_decoder(
        eval,
        &dir,
        full,
        match_pattern.as_ref(),
        nosort,
        count,
        syntax,
        decode_file_name_lisp,
    )
    .map_err(|e| signal_directory_files_error(e, &dir))?;
    Ok(Value::list(
        files.into_iter().map(Value::heap_string).collect(),
    ))
}

// ===========================================================================
// Context-dependent builtins
// ===========================================================================

fn expect_int(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

fn expect_file_offset(value: &Value) -> Result<i64, Flow> {
    let offset = expect_int(value)?;
    if offset < 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("file-offset"), *value],
        ));
    }
    Ok(offset)
}

fn current_buffer_id_or_error(
    buffers: &neovm_edit::buffer::BufferManager,
) -> Result<neovm_edit::buffer::BufferId, Flow> {
    buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

fn emacs_char_boundary(bytes: &[u8], byte_pos: usize, multibyte: bool) -> bool {
    if byte_pos > bytes.len() {
        return false;
    }
    if !multibyte || byte_pos == 0 || byte_pos == bytes.len() {
        return true;
    }
    neovm_value::emacs_char::char_head_p(bytes[byte_pos])
}

fn previous_emacs_char_boundary(bytes: &[u8], mut byte_pos: usize, multibyte: bool) -> usize {
    byte_pos = byte_pos.min(bytes.len());
    while byte_pos > 0 && !emacs_char_boundary(bytes, byte_pos, multibyte) {
        byte_pos -= 1;
    }
    byte_pos
}

fn common_replacement_prefix_bytes(
    old_bytes: &[u8],
    old_multibyte: bool,
    new_bytes: &[u8],
    new_multibyte: bool,
) -> usize {
    let mut prefix = 0usize;
    let limit = old_bytes.len().min(new_bytes.len());
    while prefix < limit && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    let old_prefix = previous_emacs_char_boundary(old_bytes, prefix, old_multibyte);
    let new_prefix = previous_emacs_char_boundary(new_bytes, prefix, new_multibyte);
    old_prefix.min(new_prefix)
}

fn common_replacement_suffix_bytes(
    old_bytes: &[u8],
    old_multibyte: bool,
    new_bytes: &[u8],
    new_multibyte: bool,
    prefix: usize,
) -> usize {
    let old_tail_limit = old_bytes.len().saturating_sub(prefix);
    let new_tail_limit = new_bytes.len().saturating_sub(prefix);
    let mut suffix = 0usize;
    let limit = old_tail_limit.min(new_tail_limit);
    while suffix < limit
        && old_bytes[old_bytes.len() - suffix - 1] == new_bytes[new_bytes.len() - suffix - 1]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!emacs_char_boundary(old_bytes, old_bytes.len() - suffix, old_multibyte)
            || !emacs_char_boundary(new_bytes, new_bytes.len() - suffix, new_multibyte))
    {
        suffix -= 1;
    }
    suffix
}

fn char_count_for_lisp_string_byte_prefix(text: &LispString, byte_pos: usize) -> usize {
    if text.is_multibyte() {
        neovm_value::emacs_char::byte_to_char_pos(text.as_bytes(), byte_pos)
    } else {
        byte_pos
    }
}

fn restore_point_after_file_replace(
    buffers: &mut neovm_edit::buffer::BufferManager,
    current_id: neovm_edit::buffer::BufferId,
    saved_point_char: usize,
    same_at_start_char: usize,
    same_at_end_char: usize,
    inserted_chars: usize,
) -> Result<(), Flow> {
    let new_point_char = if saved_point_char <= same_at_start_char {
        saved_point_char
    } else if saved_point_char <= same_at_end_char {
        let old_size = same_at_end_char.saturating_sub(same_at_start_char);
        if old_size == 0 {
            same_at_start_char
        } else {
            same_at_start_char
                + ((inserted_chars as f64 / old_size as f64)
                    * (saved_point_char - same_at_start_char) as f64) as usize
        }
    } else {
        saved_point_char
            .saturating_add(inserted_chars)
            .saturating_sub(same_at_end_char.saturating_sub(same_at_start_char))
    };
    let point = {
        let buf = buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let point_char = CharPos0::new(new_point_char).min(buf.total_char_end_pos());
        TextPositionAnchor::new(
            point_char,
            buf.char_pos_to_emacs_byte_pos_clamped(point_char),
        )
    };
    buffers
        .set_buffer_point_anchor(current_id, point)
        .map(|_| ())
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

fn signal_and_delete_file_replace_region(
    eval: &mut Context,
    current_id: neovm_edit::buffer::BufferId,
    byte_range: EmacsByteRange,
    signal_hooks: bool,
) -> Result<(), Flow> {
    if byte_range.is_empty() {
        return Ok(());
    }
    let change = neovm_edit::emacs_core::editfns::text_change_for_deletion_in_manager(
        &eval.edit.buffers,
        current_id,
        byte_range,
    )?;
    if signal_hooks {
        let permit =
            neovm_edit::emacs_core::editfns::signal_before_named_buffer(eval, current_id, change)?;
        eval.edit
            .buffers
            .delete_measured(&permit, change.old_range())
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    } else {
        eval.edit
            .buffers
            .delete_file_replace_unhooked(current_id, change.old_range())
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    }
    if signal_hooks {
        neovm_edit::emacs_core::editfns::signal_after_text_change(eval, change)?;
    }
    Ok(())
}

fn signal_and_insert_file_replace_text(
    eval: &mut Context,
    current_id: neovm_edit::buffer::BufferId,
    byte_pos: EmacsBytePos,
    text: &LispString,
    signal_hooks: bool,
) -> Result<(), Flow> {
    if text.is_empty() {
        return Ok(());
    }
    // The deletion's before-change hook may have selected another buffer.
    // GNU's `insert_from_buffer` writes that `current_buffer` (fileio.c:4854).
    // The unhooked arm still writes the buffer the replacement was measured in.
    let edited = if signal_hooks {
        eval.edit.buffers.current_buffer_id().unwrap_or(current_id)
    } else {
        current_id
    };
    eval.edit
        .buffers
        .goto_buffer_emacs_byte_pos(edited, byte_pos)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let change =
        neovm_edit::emacs_core::editfns::text_change_for_lisp_string_replacement_in_manager(
            &eval.edit.buffers,
            edited,
            EmacsByteRange::from_start_len(byte_pos, EmacsByteLen::ZERO),
            text,
        )?;
    if signal_hooks {
        let permit =
            neovm_edit::emacs_core::editfns::signal_before_named_buffer(eval, edited, change)?;
        // GNU's `insert-file-contents' REPLACE path performs a deletion and
        // then an ordinary insertion (`insert_from_buffer`), not one atomic
        // `adjust_markers_for_replace` edit.  Markers collapsed to the insert
        // position by the deletion must therefore honor their insertion type.
        neovm_edit::emacs_core::editfns::ModificationLease::insert_storage(
            &mut eval.edit.buffers,
            &permit,
            text,
        )
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    } else {
        eval.edit
            .buffers
            .insert_file_replace_unhooked(current_id, text)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    }
    if signal_hooks {
        neovm_edit::emacs_core::editfns::signal_after_text_change(eval, change)?;
    }
    Ok(())
}

/// Replacement point is a live marker through the conversion pipeline.
/// GNU records restore_point_unwind before replacing (fileio.c:4214-4220),
/// then restores it only when the complete file operation unwinds.
struct FileReplaceResult {
    inserted_chars: i64,
    point: RetainedLispValue,
}

fn capture_file_replace_point(
    eval: &mut Context,
    current_id: BufferId,
) -> Result<RetainedLispValue, Flow> {
    neovm_edit::emacs_core::marker::make_registered_point_marker(&mut eval.edit.buffers, current_id)
        .map(RetainedLispValue::from)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

fn defer_file_replace_point(
    eval: &mut Context,
    current_id: BufferId,
    inserted_chars: i64,
    pipeline_origin: EmacsBytePos,
) -> Result<FileReplaceResult, Flow> {
    let point = capture_file_replace_point(eval, current_id)?;
    eval.edit
        .buffers
        .goto_buffer_emacs_byte_pos(current_id, pipeline_origin)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    Ok(FileReplaceResult {
        inserted_chars,
        point,
    })
}

fn restore_file_replace_point(
    eval: &mut Context,
    point: Option<RetainedLispValue>,
) -> Result<(), Flow> {
    let Some(point) = point else { return Ok(()) };
    // Call the primitive directly, as GNU restore_point_unwind calls
    // Fgoto_char rather than the Lisp symbol's possibly replaced function.
    let restored = neovm_edit::emacs_core::buffer::builtin_goto_char_1(eval, *point.as_ref());
    let detached = neovm_edit::emacs_core::marker::builtin_set_marker_in_view(
        &mut neovm_edit::buffer::BufferManagerMut::new(&mut eval.edit.buffers),
        &[*point.as_ref(), Value::NIL],
    );
    restored?;
    detached?;
    Ok(())
}

/// When the entire decoded file matches the accessible buffer's prefix,
/// GNU only deletes the remaining tail (fileio.c:4484-4491,4776-4789).
/// Point follows that deletion and its hooks until the outer file operation
/// restores the original live marker; there is no middle-insertion origin.
fn replace_accessible_file_prefix(
    eval: &mut Context,
    current_id: BufferId,
    delete_range: EmacsByteRange,
    signal_hooks: bool,
    hide_visited_file_name_during_replace: bool,
) -> Result<FileReplaceResult, Flow> {
    // Own point before any filename-binding watchers or modification hooks.
    // After successful return the outer callback pipeline owns its cleanup.
    let point = capture_file_replace_point(eval, current_id)?;
    let specpdl_count = eval.specpdl().len();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let deletion = (|| -> Result<i64, Flow> {
            if !delete_range.is_empty() && hide_visited_file_name_during_replace {
                eval.try_specbind_or_unwind_to(
                    specpdl_count,
                    intern("buffer-file-name"),
                    Value::NIL,
                )?;
            }
            signal_and_delete_file_replace_region(eval, current_id, delete_range, signal_hooks)?;
            Ok(0)
        })();
        finish_inserted_count_scope(eval, specpdl_count, deletion)
    }));
    match result {
        Ok(Ok(inserted_chars)) => Ok(FileReplaceResult {
            inserted_chars,
            point,
        }),
        Ok(Err(flow)) => {
            restore_file_replace_point(eval, Some(point))?;
            Err(flow)
        }
        Err(panic) => {
            // Match callback containment elsewhere: discard native unwind
            // storage without running more Lisp binding watchers, retain the
            // original panic, and detach the point marker before resuming.
            eval.discard_specpdl_to(specpdl_count);
            if let Err(restore_error) = restore_file_replace_point(eval, Some(point)) {
                tracing::error!(
                    ?restore_error,
                    "point restoration failed during prefix file replacement panic"
                );
            }
            std::panic::resume_unwind(panic);
        }
    }
}

/// Returns the *net* number of characters inserted after eliding the
/// unchanged head/tail affixes, matching GNU's final `inserted = PT - temp`
/// in the REPLACE branch of `Finsert_file_contents` (fileio.c).  When the new
/// text is byte-identical to the accessible buffer text this is 0.
fn replace_accessible_portion_for_insert_file_contents(
    eval: &mut Context,
    current_id: neovm_edit::buffer::BufferId,
    text: &LispString,
    signal_hooks: bool,
    hide_visited_file_name_during_replace: bool,
) -> Result<FileReplaceResult, Flow> {
    let (
        accessible_range,
        accessible_start_char,
        accessible_end_char,
        old_point_char,
        old_multibyte,
        old_text,
    ) = {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let accessible = buf.accessible_emacs_byte_region();
        let range = accessible.range();
        let edit_range = buf.edit_range_for_emacs_byte_range(range);
        (
            range,
            edit_range.char_start().get(),
            edit_range.char_end().get(),
            buf.point_char_pos().get(),
            buf.get_multibyte(),
            buf.buffer_substring_lisp_string_range(range),
        )
    };
    let old_bytes = old_text.as_bytes();
    let new_bytes = text.as_bytes();
    let prefix =
        common_replacement_prefix_bytes(old_bytes, old_multibyte, new_bytes, text.is_multibyte());
    let suffix = common_replacement_suffix_bytes(
        old_bytes,
        old_multibyte,
        new_bytes,
        text.is_multibyte(),
        prefix,
    );

    if prefix == new_bytes.len() {
        return replace_accessible_file_prefix(
            eval,
            current_id,
            EmacsByteRange::new(
                accessible_range.start().add_len(EmacsByteLen::new(prefix)),
                accessible_range.end(),
            ),
            signal_hooks,
            hide_visited_file_name_during_replace,
        );
    }

    let delete_range = EmacsByteRange::new(
        accessible_range.start().add_len(EmacsByteLen::new(prefix)),
        accessible_range
            .end()
            .saturating_sub_len(EmacsByteLen::new(suffix)),
    );
    let insert_start = prefix;
    let insert_end = new_bytes.len() - suffix;
    let insert_text = text.slice(insert_start, insert_end).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Invalid replacement text slice")],
        )
    })?;
    let same_at_start_char =
        accessible_start_char + char_count_for_lisp_string_byte_prefix(&old_text, prefix);
    let same_at_end_char =
        accessible_end_char - char_count_for_lisp_string_byte_prefix(&old_text, suffix);
    let inserted_chars = insert_text.schars();

    // GNU `Finsert_file_contents' temporarily binds `buffer-file-name' to nil
    // while a VISIT+REPLACE mutates an unnarrowed buffer.  Change preparation
    // otherwise treats the stale visited modtime as a user edit and asks about
    // a supersession threat, even though this mutation is making the buffer
    // match the file.  Keep the binding scoped to the actual replacement:
    // byte-identical reads above remain true no-ops, including for variable
    // watchers.
    let specpdl_count = eval.specpdl().len();
    if hide_visited_file_name_during_replace {
        eval.try_specbind_or_unwind_to(specpdl_count, intern("buffer-file-name"), Value::NIL)?;
    }
    let replace_result = (|| -> Result<i64, Flow> {
        signal_and_delete_file_replace_region(eval, current_id, delete_range, signal_hooks)?;
        signal_and_insert_file_replace_text(
            eval,
            current_id,
            delete_range.start(),
            &insert_text,
            signal_hooks,
        )?;
        // GNU `SET_PT_BOTH (temp, same_at_start)` (fileio.c:4859) runs in the
        // buffer the replacement just wrote, which a before-change hook may
        // have selected.
        let edited = if signal_hooks {
            eval.edit.buffers.current_buffer_id().unwrap_or(current_id)
        } else {
            current_id
        };
        restore_point_after_file_replace(
            &mut eval.edit.buffers,
            edited,
            old_point_char,
            same_at_start_char,
            same_at_end_char,
            inserted_chars,
        )?;
        Ok(inserted_chars as i64)
    })();
    let inserted_chars = finish_inserted_count_scope(eval, specpdl_count, replace_result)?;
    // Finish the temporary filename binding before handing point ownership
    // to the outer callback pipeline.
    defer_file_replace_point(eval, current_id, inserted_chars, delete_range.start())
}

fn finish_inserted_count_scope(
    eval: &mut Context,
    specpdl_count: usize,
    result: Result<i64, Flow>,
) -> Result<i64, Flow> {
    match result {
        Ok(inserted) => eval
            .unbind_to_with_result(specpdl_count, Ok(Value::NIL))
            .map(|_| inserted),
        Err(flow) => match eval.unbind_to_with_result(specpdl_count, Err(flow)) {
            Err(flow) => Err(flow),
            Ok(_) => unreachable!("unwinding an error cannot produce a value"),
        },
    }
}

/// Inserts CONTENTS into the current buffer.  For a REPLACE request this
/// returns the affix-elided net inserted count and deferred point marker.
/// A plain insert returns None and the caller keeps its full decoded count.
fn insert_file_contents_into_current_buffer_in_state(
    eval: &mut Context,
    current_id: neovm_edit::buffer::BufferId,
    contents: &LispString,
    replace_requested: bool,
    signal_hooks: bool,
    hide_visited_file_name_during_replace: bool,
) -> Result<Option<FileReplaceResult>, Flow> {
    if replace_requested {
        replace_accessible_portion_for_insert_file_contents(
            eval,
            current_id,
            contents,
            signal_hooks,
            hide_visited_file_name_during_replace,
        )
        .map(Some)
    } else {
        // GNU Emacs: insert-file-contents inserts text at point but does NOT
        // advance point past the inserted text (unlike regular `insert`).
        // It calls TEMP_SET_PT_BOTH(BEG, BEG_BYTE) to keep point at the
        // beginning of the inserted region.
        let pt_before = eval
            .edit
            .buffers
            .get(current_id)
            .map(|b| b.point_anchor())
            .unwrap_or_else(|| TextPositionAnchor::new(CharPos0::ZERO, EmacsBytePos::ZERO));
        let change =
            neovm_edit::emacs_core::editfns::text_change_for_lisp_string_replacement_in_manager(
                &eval.edit.buffers,
                current_id,
                EmacsByteRange::from_start_len(pt_before.emacs_byte_pos(), EmacsByteLen::ZERO),
                contents,
            )?;
        if signal_hooks && !contents.is_empty() {
            let permit = neovm_edit::emacs_core::editfns::signal_before_named_buffer(
                eval, current_id, change,
            )?;
            neovm_edit::emacs_core::editfns::ModificationLease::insert_storage(
                &mut eval.edit.buffers,
                &permit,
                contents,
            )
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        } else {
            eval.edit
                .buffers
                .insert_file_replace_unhooked(current_id, contents)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        }
        if signal_hooks && !contents.is_empty() {
            neovm_edit::emacs_core::editfns::signal_after_text_change(eval, change)?;
        }
        // Restore point to before the insertion (matching GNU).
        let _ = eval
            .edit
            .buffers
            .set_buffer_point_anchor(current_id, pt_before);
        Ok(None)
    }
}

/// GNU fileio.c validates each conversion callback's count against the
/// current accessible suffix: a fixnum in [0, ZV - PT], or inserted-chars.
fn expect_inserted_char_count(eval: &Context, value: &Value) -> Result<i64, Flow> {
    let buffer = eval
        .edit
        .buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let room = buffer
        .point_max_char_pos()
        .get()
        .checked_sub(buffer.point_char_pos().get());
    if let Some(inserted) = value.as_fixnum()
        && let Ok(units) = usize::try_from(inserted)
        && room.is_some_and(|room| units <= room)
    {
        return Ok(inserted);
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("inserted-chars"), *value],
    ))
}

/// INSERTED as GNU takes it from a file name handler's value
/// (src/fileio.c:4168-4170): N from `(FILE N)` when N is a fixnum in
/// `[0, ZV - PT]`; 0 otherwise.  jka-compr, for one, reports a count that
/// can exceed `ZV - PT`, and then gets no `format-decode` or hooks.
fn handler_reported_inserted_chars(buf: &neovm_edit::buffer::Buffer, handler_result: Value) -> i64 {
    let count = if handler_result.is_cons() && handler_result.cons_cdr().is_cons() {
        handler_result.cons_cdr().cons_car().as_fixnum()
    } else {
        None
    };
    let room = buf
        .point_max_char_pos()
        .saturating_offset_from(buf.point_char_pos())
        .get();
    match (count, i64::try_from(room)) {
        (Some(count), Ok(room)) if (0..=room).contains(&count) => count,
        _ => 0,
    }
}

/// Ownership of VISIT metadata at GNU's common `handled` phase. Native
/// sources retain the exact pre-open ENCODE_FILE result for the second unlock.
#[derive(Clone, Copy)]
enum InsertFileVisitSource<'a> {
    Handler,
    Native {
        filename: &'a LispString,
        encoded_filename: &'a RetainedLispValue,
        metadata: &'a fs::Metadata,
    },
    NotFound {
        filename: &'a LispString,
        encoded_filename: &'a RetainedLispValue,
        mtime_error: VisitedFileModtime,
    },
}

/// A successful descriptor snapshot or the owned error GNU delays until
/// after VISIT completion. Descriptor/status/read errors never enter NotFound.
enum NativeInsertFileRead {
    Opened(fs::Metadata),
    NotFound {
        error: std::io::Error,
        mtime_error: VisitedFileModtime,
    },
}

fn complete_insert_file_visit(
    eval: &mut Context,
    empty_undo_list_p: bool,
    source: Option<InsertFileVisitSource<'_>>,
) -> Result<(), Flow> {
    let Some(source) = source else {
        return Ok(());
    };
    // GNU fileio.c:5148-5169 operates on the buffer current AFTER decoding
    // and file after-change, before coding/format callbacks can select another.
    let current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
    if empty_undo_list_p {
        let _ = eval
            .edit
            .buffers
            .configure_buffer_undo_list(current_id, Value::NIL);
    }
    let native_filename = match source {
        InsertFileVisitSource::Handler => None,
        InsertFileVisitSource::Native {
            filename,
            encoded_filename,
            metadata,
        } => {
            if let Some(buffer) = eval.edit.buffers.get_mut(current_id) {
                let modtime = metadata
                    .modified()
                    .ok()
                    .and_then(representable_file_timestamp)
                    .map_or(VisitedFileModtime::Unknown, |timestamp| {
                        VisitedFileModtime::Known {
                            sec: timestamp.seconds(),
                            nsec: timestamp.nanoseconds() as i32,
                        }
                    });
                buffer.set_visited_file_modtime(modtime);
                // Size remains available when timestamp extraction or its
                // Lisp representation fails; neither value gates the other.
                buffer.set_modtime_size(if metadata.is_file() {
                    i64::try_from(metadata.len()).ok()
                } else {
                    None
                });
            }
            Some((filename, encoded_filename))
        }
        InsertFileVisitSource::NotFound {
            filename,
            encoded_filename,
            mtime_error,
        } => {
            if let Some(buffer) = eval.edit.buffers.get_mut(current_id) {
                buffer.set_visited_file_modtime(mtime_error);
                buffer.set_modtime_size(None);
            }
            Some((filename, encoded_filename))
        }
    };
    if let Some((filename, _)) = native_filename {
        let _ = eval
            .edit
            .buffers
            .set_buffer_file_name(current_id, Value::heap_string(filename.clone()));
    }
    // SAVE_MODIFF = MODIFF; BUF_AUTOSAVE_MODIFF = MODIFF;
    // save_length = Z - BEG. Conversion edits after this phase must be able
    // to make the buffer modified again, even when a later callback signals.
    let _ = eval
        .edit
        .buffers
        .set_buffer_modified_flag(current_id, false);
    let _ = eval.edit.buffers.set_buffer_auto_saved(current_id);
    if let Some(buffer) = eval.edit.buffers.get_mut(current_id) {
        let size = i64::try_from(buffer.total_char_len().get()).unwrap_or(i64::MAX);
        buffer.set_buffer_local("buffer-saved-size", Value::fixnum(size));
    }
    if let Some((_, encoded_filename)) = native_filename {
        let truename = eval
            .edit
            .buffers
            .current_buffer()
            .and_then(|buffer| buffer.buffer_local_value("buffer-file-truename"))
            .unwrap_or(Value::NIL);
        if !truename.is_nil() {
            super::filelock::unlock_file(eval, truename)?;
        }
        // Handler-aware unlocks may select a different current buffer. Keep
        // the pre-open encoded object even if they change filename coding.
        super::filelock::unlock_file(eval, *encoded_filename.as_ref())?;
    }
    Ok(())
}

/// The rest of `insert-file-contents` once a file name handler has done the
/// reading.  GNU's handler branch does `goto handled` (src/fileio.c:4163-4171)
/// rather than returning, so the handler's insertion still gets the VISIT
/// bookkeeping (:5148-5169), `after-insert-file-set-coding`, `format-decode`
/// and `after-insert-file-functions` (:5174-5306).  No coding system was
/// decided here, so `last-coding-system-used` stays whatever the handler left
/// (:5171-5172).  The handler's own value is returned unless it is nil
/// (:5331-5332).
fn finish_handled_insert_file_contents(
    eval: &mut Context,
    filename: &neovm_value::heap_types::LispString,
    handler_result: Value,
    visit: bool,
    replace_requested: bool,
    empty_undo_list_p: bool,
) -> EvalResult {
    // GNU continues with whatever buffer is current after the handler.
    let current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
    let inserted = handler_reported_inserted_chars(
        eval.edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        handler_result,
    );

    complete_insert_file_visit(
        eval,
        empty_undo_list_p,
        visit.then_some(InsertFileVisitSource::Handler),
    )?;

    let roots = eval.save_specpdl_roots();
    eval.push_specpdl_root(handler_result);
    let pipeline_result = run_after_insert_file_pipeline(eval, visit, replace_requested, inserted);
    eval.restore_specpdl_roots(roots);
    let inserted = pipeline_result?;

    if handler_result.is_nil() {
        Ok(Value::list(vec![
            Value::heap_string(filename.clone()),
            Value::fixnum(inserted),
        ]))
    } else {
        Ok(handler_result)
    }
}

/// Each format/hook phase owns its own live REPLACE extent and point.
/// Format results are mandatory counts; an after-insert hook may return nil.
#[derive(Clone, Copy)]
enum FileConversionCallback {
    FormatDecode,
    AfterInsert(Value),
}

fn call_file_conversion_callback(
    eval: &mut Context,
    callback: FileConversionCallback,
    visit: Value,
    replace_requested: bool,
    inserted: i64,
) -> Result<i64, Flow> {
    // GNU fileio.c:5216-5237/5263-5281 repeats this snapshot separately
    // around every REPLACE callback, using the buffer current at that phase.
    let (argument, replace_state) = if replace_requested {
        let current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
        let buffer = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let state = (
            buffer.point_char_pos().to_lisp(),
            buffer.chars_modified_tick(),
        );
        let length = buffer.accessible_char_len().get() as i64;
        let start = buffer.accessible_emacs_byte_region().start();
        eval.edit
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, start)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        (length, Some(state))
    } else {
        (inserted, None)
    };
    let result = match callback {
        FileConversionCallback::FormatDecode => eval.funcall_general(
            Value::symbol("format-decode"),
            vec![Value::NIL, Value::fixnum(argument), visit],
        )?,
        FileConversionCallback::AfterInsert(function) => {
            eval.apply(function, vec![Value::fixnum(argument)])?
        }
    };
    if matches!(callback, FileConversionCallback::AfterInsert(_)) && result.is_nil() {
        // GNU's REPLACE nil-hook branch does not restore this phase's point.
        return Ok(inserted);
    }
    let converted = expect_inserted_char_count(eval, &result)?;
    if let Some((point, chars_modiff)) = replace_state {
        let unchanged = eval
            .edit
            .buffers
            .current_buffer()
            .is_some_and(|buffer| buffer.chars_modified_tick() == chars_modiff);
        if unchanged {
            // Restore in the current buffer without selecting the original.
            // Rebuild its byte coordinate from the saved character position;
            // a callback can have selected a differently encoded buffer.
            neovm_edit::emacs_core::buffer::builtin_goto_char_1(
                eval,
                Value::fixnum(point.as_i64()),
            )?;
            return Ok(inserted);
        }
    }
    Ok(converted)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn run_after_insert_file_pipeline(
    eval: &mut Context,
    visit: bool,
    replace_requested: bool,
    inserted_chars: i64,
) -> Result<i64, Flow> {
    let visit_value = if visit { Value::T } else { Value::NIL };
    let mut inserted = inserted_chars;

    if eval.obarray().fboundp("after-insert-file-set-coding") {
        let result = eval.funcall_general(
            Value::symbol("after-insert-file-set-coding"),
            vec![Value::fixnum(inserted), visit_value],
        )?;
        if !result.is_nil() {
            inserted = expect_inserted_char_count(eval, &result)?;
        }
    }
    if inserted <= 0 || !eval.obarray().fboundp("format-decode") {
        return Ok(inserted);
    }
    let specpdl_count = eval.specpdl().len();
    eval.try_specbind_or_unwind_to(
        specpdl_count,
        intern("inhibit-point-motion-hooks"),
        Value::T,
    )?;
    eval.try_specbind_or_unwind_to(
        specpdl_count,
        intern("inhibit-modification-hooks"),
        Value::T,
    )?;
    // GNU saves undo in the buffer current after the coding callback and
    // dynamic bindings. Only the normal completion restores it; a Flow
    // keeps the selected buffer and disabled undo (fileio.c:5198,5288-5303).
    let saved_undo_list = eval
        .edit
        .buffers
        .current_buffer()
        .map(neovm_edit::buffer::Buffer::get_undo_list);
    if let Some(buffer) = eval.edit.buffers.current_buffer_mut() {
        buffer.set_undo_list(Value::T);
    }
    let undo_root = eval.save_specpdl_roots();
    if let Some(saved) = saved_undo_list {
        eval.push_specpdl_root(saved);
    }
    let pipeline_result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<i64, Flow> {
            inserted = call_file_conversion_callback(
                eval,
                FileConversionCallback::FormatDecode,
                visit_value,
                replace_requested,
                inserted,
            )?;
            let hook_sym = intern("after-insert-file-functions");
            let hook_value = eval.visible_variable_value_or_nil("after-insert-file-functions");
            let functions = neovm_eval::emacs_core::hook_runtime::collect_hook_functions_in_state(
                eval, hook_sym, hook_value, true,
            );
            if !functions.is_empty() {
                let roots = eval.save_specpdl_roots();
                for function in &functions {
                    eval.push_specpdl_root(*function);
                }
                let result = (|| -> Result<i64, Flow> {
                    for function in &functions {
                        inserted = call_file_conversion_callback(
                            eval,
                            FileConversionCallback::AfterInsert(*function),
                            visit_value,
                            replace_requested,
                            inserted,
                        )?;
                    }
                    Ok(inserted)
                })();
                eval.restore_specpdl_roots(roots);
                inserted = result?;
            }
            Ok(inserted)
        }));
    let pipeline_result = match pipeline_result {
        Ok(result) => result,
        Err(panic) => {
            // Native panic cleanup retires storage, preserving both the
            // panic and the Lisp-visible callback-selected state (P4.11).
            eval.restore_specpdl_roots(undo_root);
            eval.discard_specpdl_to(specpdl_count);
            std::panic::resume_unwind(panic);
        }
    };
    eval.restore_specpdl_roots(undo_root);
    if pipeline_result.is_err() {
        return finish_inserted_count_scope(eval, specpdl_count, pipeline_result);
    }
    if let (Some(saved), Some(buffer)) = (saved_undo_list, eval.edit.buffers.current_buffer_mut()) {
        buffer.set_undo_list(saved);
    }
    finish_inserted_count_scope(eval, specpdl_count, pipeline_result)
}

/// A position in the character stream consumed by GNU's `a_write`.
///
/// Keeping this distinct from byte offsets prevents multibyte annotations from
/// being placed using storage coordinates.  GNU annotation positions are
/// 1-based buffer character positions, including the region end boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct WriteAnnotationPosition(LispCharPos1);

/// The callback result that contributed an annotation.  GNU merges a newer
/// callback's whole list before an older list when their positions tie.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct WriteAnnotationBatch(usize);

/// Stable order inside one callback result.  This is intentionally a distinct
/// type from `WriteAnnotationBatch`: reversing batches must never reverse the
/// annotations within a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct WriteAnnotationBatchIndex(usize);

#[derive(Clone)]
enum WriteAnnotationPayload {
    Text(LispString),
    /// GNU consumes a non-string annotation at its position but emits no text
    /// (`a_write`, src/fileio.c:6013-6021).
    NoText,
}

#[derive(Clone)]
struct WriteAnnotation {
    position: WriteAnnotationPosition,
    payload: WriteAnnotationPayload,
    batch: WriteAnnotationBatch,
    batch_index: WriteAnnotationBatchIndex,
    original_pair: Value,
}

#[derive(Default)]
struct WriteAnnotationStream {
    entries: Vec<WriteAnnotation>,
    next_batch: usize,
}

impl WriteAnnotationStream {
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn as_lisp_list(&self) -> Value {
        let pairs: Vec<Value> = self
            .entries
            .iter()
            .map(|annotation| annotation.original_pair)
            .collect();
        Value::list(pairs)
    }

    fn merge_callback_result(&mut self, eval: &mut Context, result: Value) -> Result<(), Flow> {
        let pairs = list_to_vec(&result).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), result],
            )
        })?;

        let batch = WriteAnnotationBatch(self.next_batch);
        self.next_batch += 1;
        for (batch_index, pair) in pairs.into_iter().enumerate() {
            if !pair.is_cons() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("consp"), pair],
                ));
            }
            let position_value = pair.cons_car();
            let position = position_value.as_fixnum().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("integerp"), position_value],
                )
            })?;
            let payload_value = pair.cons_cdr();
            // Later callbacks can unlink this pair from the result list,
            // replace its cdr, and collect. The native stream retains both
            // the pair and its original text/property snapshot until the
            // complete native write root checkpoint retires.
            eval.push_specpdl_root(pair);
            eval.push_specpdl_root(payload_value);
            let payload = payload_value
                .as_lisp_string()
                .cloned()
                .map(WriteAnnotationPayload::Text)
                .unwrap_or(WriteAnnotationPayload::NoText);
            if let WriteAnnotationPayload::Text(text) = &payload {
                root_native_string_properties(eval, text);
            }
            self.entries.push(WriteAnnotation {
                position: WriteAnnotationPosition(LispCharPos1::new(position)),
                payload,
                batch,
                batch_index: WriteAnnotationBatchIndex(batch_index),
                original_pair: pair,
            });
        }

        self.entries.sort_by(|left, right| {
            left.position
                .cmp(&right.position)
                .then_with(|| right.batch.cmp(&left.batch))
                .then_with(|| left.batch_index.cmp(&right.batch_index))
        });
        Ok(())
    }

    fn intersperse(
        &self,
        source: &LispString,
        source_start: LispCharPos1,
        source_end: LispCharPos1,
    ) -> LispString {
        let mut output = source
            .slice(0, 0)
            .expect("an empty Lisp string prefix is always in bounds");
        let mut source_char_cursor = 0usize;
        let source_start = source_start.as_i64();
        let source_end = source_end.as_i64();

        for annotation in &self.entries {
            let position = annotation.position.0.as_i64();
            if position < source_start || position > source_end {
                continue;
            }
            let annotation_char_offset = usize::try_from(position - source_start)
                .expect("an in-range annotation offset is nonnegative")
                .min(source.schars());
            let byte_start = source.char_to_byte_pos(source_char_cursor);
            let byte_end = source.char_to_byte_pos(annotation_char_offset);
            let source_piece = source
                .slice(byte_start, byte_end)
                .expect("character-derived Lisp string slice is in bounds");
            output = output.concat(&source_piece);
            if let WriteAnnotationPayload::Text(text) = &annotation.payload {
                output = output.concat(text);
            }
            source_char_cursor = annotation_char_offset;
        }

        let byte_start = source.char_to_byte_pos(source_char_cursor);
        let source_tail = source
            .slice(byte_start, source.sbytes())
            .expect("Lisp string tail is in bounds");
        output.concat(&source_tail)
    }
}

/// The mutually exclusive sources accepted by `write-region`.
///
/// GNU intentionally skips annotation callbacks when START is a string.  This
/// enum makes that rule exhaustive: only `BufferRegion` can enter annotation
/// collection, while `Literal` carries its already-complete content.
enum WriteRegionSource {
    Literal {
        content: LispString,
        coding_buffer: BufferId,
    },
    BufferRegion {
        buffer: BufferId,
        start: LispCharPos1,
        end: LispCharPos1,
    },
}

impl WriteRegionSource {
    fn buffer_region(
        buffers: &neovm_edit::buffer::BufferManager,
        buffer: BufferId,
        start: Value,
        end: Value,
    ) -> Result<Self, Flow> {
        let buf = buffers
            .get(buffer)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let byte_range = if start.is_nil() {
            buf.accessible_emacs_byte_range()
        } else {
            neovm_edit::emacs_core::position::LispRegionArgs::from_values(buffers, start, end)?
                .accessible_byte_range(buf)?
        };
        Ok(Self::BufferRegion {
            buffer,
            start: buf.emacs_byte_pos_to_lisp_char_pos(byte_range.start()),
            end: buf.emacs_byte_pos_to_lisp_char_pos(byte_range.end()),
        })
    }

    fn whole_accessible_buffer(
        buffers: &neovm_edit::buffer::BufferManager,
        buffer: BufferId,
    ) -> Result<Self, Flow> {
        let buf = buffers
            .get(buffer)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        Ok(Self::BufferRegion {
            buffer,
            start: buf.point_min_lisp_char_pos(),
            end: buf.point_max_lisp_char_pos(),
        })
    }

    fn content(&self, buffers: &neovm_edit::buffer::BufferManager) -> Result<LispString, Flow> {
        match self {
            Self::Literal { content, .. } => Ok(content.clone()),
            Self::BufferRegion { buffer, start, end } => {
                let buf = buffers
                    .get(*buffer)
                    .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
                Ok(buf.buffer_substring_lisp_string_range(EmacsByteRange::new(
                    buf.lisp_pos_to_accessible_emacs_byte_pos(*start),
                    buf.lisp_pos_to_accessible_emacs_byte_pos(*end),
                )))
            }
        }
    }

    fn coding_buffer(&self) -> BufferId {
        match self {
            Self::Literal { coding_buffer, .. } => *coding_buffer,
            Self::BufferRegion { buffer, .. } => *buffer,
        }
    }

    fn coding_bounds(&self) -> (Value, Value) {
        match self {
            Self::Literal { content, .. } => (Value::heap_string(content.clone()), Value::NIL),
            Self::BufferRegion { start, end, .. } => {
                (Value::fixnum(start.as_i64()), Value::fixnum(end.as_i64()))
            }
        }
    }

    fn apply_annotations(
        &self,
        buffers: &neovm_edit::buffer::BufferManager,
        annotations: &WriteAnnotationStream,
    ) -> Result<LispString, Flow> {
        let content = self.content(buffers)?;
        match self {
            Self::Literal { .. } => Ok(content),
            Self::BufferRegion { start, end, .. } => {
                Ok(annotations.intersperse(&content, *start, *end))
            }
        }
    }
}

struct PreparedWriteRegion {
    content: LispString,
    source: WriteRegionSource,
    original_buffer: BufferId,
    annotation_buffers: Vec<BufferId>,
}

impl PreparedWriteRegion {
    fn run_post_annotation_functions(
        &self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<(), Flow> {
        let result = (|| {
            // GNU conses each newly selected annotation buffer onto the front,
            // so cleanup visits the most recent buffer first and the original
            // buffer last (`src/fileio.c:5804-5819`).  Each switch is
            // `Fset_buffer`, never `record_buffer`: saving must not reorder
            // `Vbuffer_alist`, which only the window display path
            // (`set_window_buffer`, `window.c:582`) reorders.
            for buffer in self.annotation_buffers.iter().rev().copied() {
                if eval.edit.buffers.get(buffer).is_none() {
                    continue;
                }
                eval.set_current_buffer_unrecorded(buffer)?;
                let function =
                    eval.visible_variable_value_or_nil("write-region-post-annotation-function");
                if neovm_eval::emacs_core::builtins::value_is_function(eval, function) {
                    let _ = eval.apply(function, vec![])?;
                }
            }
            Ok(())
        })();
        eval.restore_current_buffer_if_live(self.original_buffer);
        result
    }
}

// A native file operation can run arbitrary handlers and annotation callbacks.
// Keep its root suffix scoped through Flow returns and Rust panic without an
// escaping Context pointer or a new evaluator interface.
pub(super) struct NativeFileRoots<'owner> {
    eval: &'owner mut Context,
    mark: neovm_eval::emacs_core::eval::SpecpdlRootScopeState,
}

impl<'owner> NativeFileRoots<'owner> {
    pub(super) fn enter(eval: &'owner mut Context) -> Self {
        let mark = eval.save_specpdl_roots();
        Self { eval, mark }
    }

    pub(super) fn context(&mut self) -> &mut Context {
        self.eval
    }
}

impl Drop for NativeFileRoots<'_> {
    fn drop(&mut self) {
        self.eval.restore_specpdl_roots(self.mark);
    }
}

// Rust owns a native string's bytes and copied interval table; the Lisp values
// in that table still need roots if a callback detaches the original properties.
// Capture those values without allocating a second heap string.
fn root_native_string_properties(eval: &mut Context, text: &LispString) {
    neovm_value::gc_trace::GcTrace::trace_roots_with(text, &mut |value| {
        eval.push_specpdl_root(value);
    });
}

fn prepare_write_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    original_buffer: BufferId,
    start: Value,
    end: Value,
) -> Result<PreparedWriteRegion, Flow> {
    let mut annotation_buffers = vec![original_buffer];
    if let Some(content) = start.as_lisp_string().cloned() {
        return Ok(PreparedWriteRegion {
            content: content.clone(),
            source: WriteRegionSource::Literal {
                content,
                coding_buffer: original_buffer,
            },
            original_buffer,
            annotation_buffers,
        });
    }

    // Preserve the caller's original explicit range. build_annotations has
    // its own callback bounds; intermediate buffer switches do not replace
    // the caller's range if callbacks ultimately return to this buffer.
    let original_source =
        WriteRegionSource::buffer_region(&eval.edit.buffers, original_buffer, start, end)?;
    let mut callback_start = start;
    let mut callback_end = end;
    let hook_sym = intern("write-region-annotate-functions");
    let hook_value = eval.visible_variable_value_or_nil("write-region-annotate-functions");
    let functions = neovm_eval::emacs_core::hook_runtime::collect_hook_functions_in_state(
        eval, hook_sym, hook_value, true,
    );
    eval.push_specpdl_root(Value::list(functions.clone()));
    let mut annotations = WriteAnnotationStream::default();

    let collection_result =
        (|| -> Result<(), Flow> {
            for function in functions {
                eval.set_variable(
                    "write-region-annotations-so-far",
                    annotations.as_lisp_list(),
                );
                let buffer_before = current_buffer_id_or_error(&eval.edit.buffers)?;
                let result = eval.apply(function, vec![callback_start, callback_end])?;
                eval.push_specpdl_root(result);
                let buffer_after = current_buffer_id_or_error(&eval.edit.buffers)?;
                if buffer_after != buffer_before {
                    annotation_buffers.push(buffer_after);
                    let buf =
                        eval.edit.buffers.get(buffer_after).ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    callback_start = Value::from_fixnum(buf.point_min_position().into());
                    callback_end = Value::from_fixnum(buf.point_max_position().into());
                    annotations.clear();
                }
                annotations.merge_callback_result(eval, result)?;
            }
            // GNU build_annotations (5933): callbacks above may recursively
            // clear auto_saving, so choose the format from CURRENT owner policy.
            let auto_format = eval.visible_variable_value_or_nil("buffer-auto-save-file-format");
            let formats = if native_auto_save_active(eval) && !auto_format.is_t() {
                auto_format
            } else {
                eval.visible_variable_value_or_nil("buffer-file-format")
            };
            eval.push_specpdl_root(formats);
            let mut tail = formats;
            let mut cycle = neovm_value::list_scan::GnuTailCycle::new(formats);
            let mut count = 0;
            while tail.is_cons() {
                eval.push_specpdl_root(tail);
                eval.push_specpdl_root(cycle.tortoise());
                let format = tail.cons_car();
                eval.set_variable(
                    "write-region-annotations-so-far",
                    annotations.as_lisp_list(),
                );
                let before = current_buffer_id_or_error(&eval.edit.buffers)?;
                let result = eval.funcall_general(
                    Value::symbol("format-annotate-function"),
                    vec![
                        format,
                        callback_start,
                        callback_end,
                        Value::make_buffer(original_buffer),
                        Value::fixnum(count),
                    ],
                )?;
                eval.push_specpdl_root(result);
                let after = current_buffer_id_or_error(&eval.edit.buffers)?;
                if after != before {
                    // Unlike ordinary annotation hooks, GNU's format phase does
                    // not enqueue the selected buffer for post-annotation hooks.
                    let buffer =
                        eval.edit.buffers.get(after).ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    callback_start = Value::from_fixnum(buffer.point_min_position().into());
                    callback_end = Value::from_fixnum(buffer.point_max_position().into());
                    annotations.clear();
                }
                // GNU merges only a cons result from format annotations; nil or
                // another non-cons result means no additional annotation stream.
                if result.is_cons() {
                    annotations.merge_callback_result(eval, result)?;
                }
                count += 1;
                tail = tail.cons_cdr();
                if tail.is_cons() {
                    cycle.check(tail)?;
                }
                eval.maybe_quit()?;
            }
            Ok(())
        })();
    if let Err(error) = collection_result {
        // GNU's only unwind here is `build_annotations_unwind`, which resets
        // `write-region-annotation-buffers` and does not select a buffer:
        // a buffer an annotation function selected before signaling stays
        // current (fileio.c:5596-5600, P4.10).
        return Err(error);
    }
    // GNU write_region (5594-5620) chooses its final source only after
    // build_annotations has returned: final buffer identity and ORIGINAL
    // START=nil decide whether to read the current accessible bounds.
    // Use that same late origin for annotation offsets and coding bounds.
    let materialized = (|| -> Result<(WriteRegionSource, LispString), Flow> {
        let final_buffer = current_buffer_id_or_error(&eval.edit.buffers)?;
        let source = if final_buffer != original_buffer || start.is_nil() {
            WriteRegionSource::whole_accessible_buffer(&eval.edit.buffers, final_buffer)?
        } else {
            original_source
        };
        let content = source.apply_annotations(&eval.edit.buffers, &annotations)?;
        Ok((source, content))
    })();
    let (source, content) = materialized?;

    Ok(PreparedWriteRegion {
        content,
        source,
        original_buffer,
        annotation_buffers,
    })
}

type DecodedFileContents = neovm_text::encoding::DecodedFileBytes;

fn has_utf8_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xEF, 0xBB, 0xBF])
}

fn file_read_coding_variable(eval: &Context) -> Option<neovm_value::intern::SymId> {
    let value = eval.visible_variable_value_or_nil("coding-system-for-read");
    match value.kind() {
        ValueKind::Nil => None,
        ValueKind::Symbol(id) => Some(id),
        ValueKind::String => value
            .as_lisp_string()
            .map(|string| intern(&neovm_value::emacs_char::to_utf8_lossy(string.as_bytes()))),
        _ => None,
    }
}

fn normalize_file_read_coding(
    eval: &Context,
    multibyte: bool,
    symbol: neovm_value::intern::SymId,
) -> Result<neovm_text::encoding::RuntimeCodingSystem, Flow> {
    let coding = neovm_text::encoding::RuntimeCodingSystem::from_symbol(symbol);
    if !coding.is_registered(eval.coding_systems()) {
        return Err(signal(
            LispCondition::CodingSystemError,
            vec![Value::from_sym_id(symbol)],
        ));
    }
    Ok(if multibyte {
        coding
    } else {
        coding.raw_text_equivalent(eval.coding_systems())
    })
}

#[derive(Clone, Copy)]
enum FileReadPosition {
    AtStart,
    AutoProbed,
}

/// Read the bounded head/tail sample used by GNU's nonempty destination path.
/// The owned descriptor is rewound separately before modification preparation;
/// these bytes select coding only, never the subsequent insertion payload.
fn decide_nonempty_file_read_coding(
    eval: &mut Context,
    file: &mut fs::File,
    regular: bool,
    filename: LispString,
    args: &[Value],
    begin: i64,
    end: i64,
) -> Result<(ReadCodingDecision, FileReadPosition), Flow> {
    if let Some(coding) = file_read_coding_variable(eval) {
        return Ok((
            ReadCodingDecision::ForRead(coding),
            FileReadPosition::AtStart,
        ));
    }
    let mut position = FileReadPosition::AtStart;
    if regular
        && !eval
            .visible_variable_value_or_nil("set-auto-coding-function")
            .is_nil()
    {
        position = FileReadPosition::AutoProbed;
        let read_error = |err| {
            signal_file_action_error_value(err, "Read error", Value::heap_string(filename.clone()))
        };
        file.seek(SeekFrom::Start(begin as u64))
            .map_err(read_error)?;
        let mut probe = Vec::new();
        eval.with_reclaim_suspended_for_os_wait(
            "fileio::decide_nonempty_file_read_coding::probe_head",
            |_token| {
                (&mut *file)
                    .take((end - begin).min(4096) as u64)
                    .read_to_end(&mut probe)
            },
        )
        .map_err(read_error)?;
        let head_end = begin + probe.len() as i64;
        if probe.len() == 4096 && head_end < end {
            let tail = file.seek(SeekFrom::End(-3072)).unwrap_or(head_end as u64) as i64;
            let tail_begin = if tail <= head_end {
                head_end
            } else {
                tail.min(end - 3072)
            };
            file.seek(SeekFrom::Start(tail_begin as u64))
                .map_err(read_error)?;
            probe.truncate(1024);
            // GNU's 16 KiB read_buf reserves its first KiB for the head.
            eval.with_reclaim_suspended_for_os_wait(
                "fileio::decide_nonempty_file_read_coding::probe_tail",
                |_token| {
                    (&mut *file)
                        .take((end - tail_begin).min(15 * 1024) as u64)
                        .read_to_end(&mut probe)
                },
            )
            .map_err(read_error)?;
        }
        if let Some(coding) = decide_auto_coding_from_probe(eval, filename.clone(), &probe)? {
            return Ok((ReadCodingDecision::AutoCoding(coding), position));
        }
    }
    Ok((
        match decide_file_name_coding_for_insert_file_contents(
            eval,
            filename,
            args.get(1).copied().unwrap_or(Value::NIL),
            args.get(2).copied().unwrap_or(Value::NIL),
            args.get(3).copied().unwrap_or(Value::NIL),
            args.get(4).copied().unwrap_or(Value::NIL),
        )? {
            Some(coding) => ReadCodingDecision::FileNameAlist(coding),
            None => ReadCodingDecision::Undecided,
        },
        position,
    ))
}

fn insert_prepared_file_contents(
    eval: &mut Context,
    buffer: neovm_edit::buffer::BufferId,
    text: &LispString,
    produced_chars: i64,
) -> Result<(), Flow> {
    let source = eval
        .edit
        .buffers
        .get(buffer)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let at = source.point_anchor();
    let char_at = source.point_char_pos();
    if !text.is_empty() {
        // Preparation ran Lisp before this live insertion point was captured.
        // GNU records the physical gap origin after those callbacks return.
        let byte_at = at.emacs_byte_pos();
        eval.treesit_begin_buffer_edit(buffer, EmacsByteRange::new(byte_at, byte_at));
    }
    eval.edit
        .buffers
        .insert_prepared_file_storage(buffer, text)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    // Logical file after-change may be suppressed even after physical output.
    // Capture storage's byte endpoint before restoring the file insertion point.
    let physical_end = if produced_chars == 0 && !text.is_empty() {
        Some(
            eval.edit
                .buffers
                .get(buffer)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
                .point_emacs_byte_pos(),
        )
    } else {
        None
    };
    // File gap insertion leaves point at its live origin before notifying Lisp.
    eval.edit
        .buffers
        .set_buffer_point_anchor(buffer, at)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    if produced_chars > 0 {
        // Produced characters can differ from unibyte storage length after a
        // before-change callback changes the destination mode (GNU produce_chars).
        neovm_edit::emacs_core::editfns::signal_after_change_chars(
            eval,
            char_at,
            neovm_edit::buffer::CharLen::ZERO,
            neovm_edit::buffer::CharLen::new(produced_chars as usize),
        )?;
    } else if let Some(end) = physical_end {
        eval.treesit_note_buffer_change(buffer, at.emacs_byte_pos());
        eval.treesit_finish_buffer_edit(buffer, end);
    }
    Ok(())
}

fn decode_insert_file_contents(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    bytes: &[u8],
    multibyte: bool,
    coding_system_for_read: Option<neovm_value::intern::SymId>,
    target: neovm_text::encoding::FileDecodeTarget,
) -> Result<DecodedFileContents, Flow> {
    // No end-of-line detection here.  GNU does it once, in `decode_eol`
    // (src/coding.c:6783-6806), inside the decoder every consumer shares -- and
    // it does it on the DECODED text with a whole-text bitmask, not on a
    // three-terminator prefix of the raw bytes.  A second, prefix-based
    // detection in this function answered a different question than the decoder
    // would: measured under GNU 31.0.90, a file holding
    // `a\r\nb\r\nc\r\nd\r\ne\nf` reads back with every CR intact and
    // `buffer-file-coding-system' `undecided-unix', because the fifth, bare LF
    // makes the text mixed; the prefix scan stopped at the third CR LF and
    // called the file DOS.
    let coding = match coding_system_for_read.filter(|coding| *coding != intern("nil")) {
        Some(coding) => coding,
        // A bare test context does not load the Lisp BOM recognizer used by
        // `set-auto-coding-function`; keep the same observable fallback.
        None if has_utf8_signature(bytes) => intern("utf-8-with-signature"),
        // GNU uses the ordinary undecided category engine here, including
        // while `load-with-code-conversion` binds set-auto-coding-for-load.
        None => intern("undecided"),
    };

    let coding = normalize_file_read_coding(eval, multibyte, coding)?;
    neovm_text::encoding::decode_file_bytes_in_context(eval, bytes, coding, target)
}

/// Which source decided the coding system `insert-file-contents` decodes with.
///
/// GNU consults exactly these, in exactly this order, and stops at the first
/// that answers: `coding-system-for-read` (src/fileio.c:4317-4318), then
/// `set-auto-coding-function` (src/fileio.c:4401-4402 for a non-empty buffer,
/// :5051-5055 for the empty-buffer path), then `file-coding-system-alist` via
/// `find-operation-coding-system` (src/fileio.c:4411-4420, :5057-5066), and
/// finally plain `undecided` (src/fileio.c:4423-4424).
///
/// The ladder is a value rather than a chain of `Option::or` calls so that
/// every rung is named: a new source cannot be spliced in without choosing
/// where it sits, and a dropped rung is a missing match arm rather than a
/// silently shorter chain.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadCodingDecision {
    /// `coding-system-for-read` was non-nil and wins outright.
    ForRead(neovm_value::intern::SymId),
    /// `set-auto-coding-function` found a `coding:` cookie, an
    /// `auto-coding-alist` entry or an `auto-coding-functions` hit.
    AutoCoding(neovm_value::intern::SymId),
    /// `file-coding-system-alist` matched the file name.
    FileNameAlist(neovm_value::intern::SymId),
    /// Nothing decided; the undecided category engine detects.
    Undecided,
}

impl ReadCodingDecision {
    /// The coding-system name to decode with, or `None` for `undecided`.
    fn coding_system(&self) -> Option<neovm_value::intern::SymId> {
        match self {
            Self::ForRead(name) | Self::AutoCoding(name) | Self::FileNameAlist(name) => Some(*name),
            Self::Undecided => None,
        }
    }
}

/// Validate the original selected value, preserving GNU's symbolp versus
/// coding-system-error distinction rather than coercing strings or dropping it.
fn checked_file_read_coding_system(
    eval: &Context,
    value: Value,
) -> Result<Option<neovm_value::intern::SymId>, Flow> {
    if value.is_nil() {
        return Ok(None);
    }
    neovm_text::emacs_core::coding::builtin_check_coding_system(
        &eval.coding_systems(),
        vec![value],
        eval.symbol_mode(),
    )?;
    value
        .as_symbol_id(eval.symbol_mode())
        .map(Some)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), value],
            )
        })
}

/// Ask `file-coding-system-alist` (through `find-operation-coding-system`)
/// which coding system this file name asks for, mirroring GNU's
/// `CALLN (Ffind_operation_coding_system, Qinsert_file_contents, ...)`
/// (src/fileio.c:4415-4419, :5061-5065) including its `XCAR` of a cons answer.
fn file_name_coding_for_insert_file_contents(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: neovm_value::heap_types::LispString,
    visit: Value,
    beg: Value,
    end: Value,
    replace: Value,
) -> EvalResult {
    let answer = neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system(
        eval,
        vec![
            Value::symbol("insert-file-contents"),
            Value::heap_string(filename),
            visit,
            beg,
            end,
            replace,
        ],
    )?;
    Ok(if answer.is_cons() {
        answer.cons_car()
    } else {
        answer
    })
}

fn decide_file_name_coding_for_insert_file_contents(
    eval: &mut Context,
    filename: LispString,
    visit: Value,
    beg: Value,
    end: Value,
    replace: Value,
) -> Result<Option<neovm_value::intern::SymId>, Flow> {
    let selected = RetainedLispValue::from(file_name_coding_for_insert_file_contents(
        eval, filename, visit, beg, end, replace,
    )?);
    checked_file_read_coding_system(eval, *selected.as_ref())
}

fn decide_auto_coding_for_insert_file_contents(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: neovm_value::heap_types::LispString,
    bytes: &[u8],
    requested: std::ops::Range<usize>,
    requested_end: Option<usize>,
) -> Result<Option<neovm_value::intern::SymId>, Flow> {
    let probe = auto_coding_probe_bytes(bytes, requested, requested_end);
    decide_auto_coding_from_probe(eval, filename, &probe)
}

fn decide_auto_coding_from_probe(
    eval: &mut Context,
    filename: LispString,
    probe: &[u8],
) -> Result<Option<neovm_value::intern::SymId>, Flow> {
    let function = eval.visible_variable_value_or_nil("set-auto-coding-function");
    if function.is_nil() || probe.is_empty() {
        return Ok(None);
    }

    let saved_current = eval.edit.buffers.current_buffer_id();
    let work_buffer = eval
        .edit
        .buffers
        .find_buffer_by_name(" *code-converting-work*")
        .unwrap_or_else(|| eval.edit.buffers.create_buffer(" *code-converting-work*"));
    eval.set_current_buffer_unrecorded(work_buffer)?;
    let old_range = eval
        .edit
        .buffers
        .get(work_buffer)
        .map(|buf| buf.full_emacs_byte_range())
        .unwrap_or(EmacsByteRange::EMPTY);
    if !old_range.is_empty() {
        eval.edit
            .buffers
            .delete_code_conversion_work_bytes(work_buffer, old_range)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    }
    eval.edit
        .buffers
        .set_buffer_multibyte_flag(work_buffer, false)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    // GNU's nonempty-buffer path probes the head and tail in a work buffer
    // (src/fileio.c, BEG < Z), unlike its whole-file empty-buffer path.
    let raw = neovm_value::heap_types::LispString::from_unibyte(probe.to_vec());
    eval.edit
        .buffers
        .insert_code_conversion_work_lisp(work_buffer, &raw)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let _ = eval
        .edit
        .buffers
        .goto_buffer_emacs_byte_pos(work_buffer, EmacsBytePos::new(0));

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eval.apply(
            function,
            vec![
                Value::heap_string(filename),
                Value::fixnum(probe.len() as i64),
            ],
        )
    }));
    // GNU records an unwind of the current buffer before entering the work
    // buffer (fileio.c:4386). Native containment must observe the same restore.
    if let Some(saved) = saved_current {
        eval.restore_current_buffer_if_live(saved);
    }
    let value = match result {
        Ok(result) => result?,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    auto_coding_system_name(eval, value)
}

fn auto_coding_system_name(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: Value,
) -> Result<Option<neovm_value::intern::SymId>, Flow> {
    let symbol_mode = eval.symbol_mode();
    // `nil` is GNU's "I did not decide" answer (`NILP (coding_system)`,
    // src/fileio.c:4411, :5057), not a coding-system name.  `nil` is a symbol
    // here, so without this guard it would come back as the name "nil" and
    // read as a decision.
    if value.is_nil() {
        return Ok(None);
    }
    let symbol = value.as_symbol_id(symbol_mode).or_else(|| {
        value
            .as_lisp_string()
            .map(|string| intern(&neovm_value::emacs_char::to_utf8_lossy(string.as_bytes())))
    });
    let Some(symbol) = symbol else {
        return Ok(None);
    };
    let coding = neovm_text::encoding::RuntimeCodingSystem::from_symbol(symbol);
    if coding.is_registered(eval.coding_systems()) {
        Ok(Some(symbol))
    } else {
        Ok(None)
    }
}

struct EvalRawUnibyteProbeHost<'a>(&'a mut neovm_eval::emacs_core::eval::Context);

impl neovm_edit::buffer::RawUnibyteProbeHost for EvalRawUnibyteProbeHost<'_> {
    fn raw_unibyte_probe_buffers(&mut self) -> neovm_edit::buffer::BufferManagerMut<'_> {
        neovm_edit::buffer::BufferManagerMut::new(&mut self.0.edit.buffers)
    }
}

impl std::ops::Deref for EvalRawUnibyteProbeHost<'_> {
    type Target = neovm_eval::emacs_core::eval::Context;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl std::ops::DerefMut for EvalRawUnibyteProbeHost<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

fn delete_staged_bytes_for_auto_coding_probe_unwind(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: neovm_edit::buffer::BufferId,
) {
    if eval.edit.buffers.get(buffer_id).is_none() {
        return;
    }
    let _ = eval.set_current_buffer_unrecorded(buffer_id);
    if let Some(buf) = eval.edit.buffers.get_mut(buffer_id) {
        buf.set_undo_list(Value::T);
    }
    let delete_range = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buf| buf.full_emacs_byte_range())
        .unwrap_or(EmacsByteRange::EMPTY);
    if !delete_range.is_empty() {
        // GNU moves the bytes into the gap without recording a new change.
        // Preserve the callback's state, including explicit mark/clean calls,
        // while deletion still collapses callback-created markers/overlays.
        let _ = eval
            .edit
            .buffers
            .with_preserved_modification_state(buffer_id, |mut buffers| {
                buffers.delete_auto_coding_probe(buffer_id, delete_range)
            });
    }
}

fn finish_restore_after_auto_coding_probe(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: neovm_edit::buffer::BufferId,
    saved_undo_list: Value,
) {
    if let Some(buf) = eval.edit.buffers.get_mut(buffer_id) {
        buf.set_undo_list(saved_undo_list);
    }
    let _ = eval
        .edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, EmacsBytePos::new(0));
}

/// GNU's nonempty-destination probe, retaining the validated requested range
/// and physical file extent. Its seek starts at physical EOF minus 3 KiB,
/// then adjusts to the requested end (fileio.c `Finsert_file_contents`).
/// `requested_end` retains the original optional END, before the range was
/// clamped to EOF: a full 4 KiB head read only remains whole if it reached END.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn auto_coding_probe_bytes(
    bytes: &[u8],
    requested: std::ops::Range<usize>,
    requested_end: Option<usize>,
) -> std::borrow::Cow<'_, [u8]> {
    const HEAD_READ: usize = 4 * 1024;
    const HEAD_KEEP: usize = 1024;
    const TAIL: usize = 3 * 1024;
    let head_end = requested.start + requested.len().min(HEAD_READ);
    if requested.len() < HEAD_READ || requested_end.is_some_and(|end| head_end >= end) {
        return std::borrow::Cow::Borrowed(&bytes[requested]);
    }
    let physical_tail = bytes.len() - TAIL;
    let tail_start = if physical_tail <= head_end {
        head_end
    } else {
        physical_tail.min(requested.end - TAIL)
    };
    let mut probe = Vec::with_capacity(HEAD_KEEP + (requested.end - tail_start));
    probe.extend_from_slice(&bytes[requested.start..requested.start + HEAD_KEEP]);
    probe.extend_from_slice(&bytes[tail_start..requested.end]);
    std::borrow::Cow::Owned(probe)
}

/// Filename fallback results must retain their raw CAR across the staged
/// buffer unwind. GNU CHECK_CODING_SYSTEM follows unbind_to (fileio.c:5073).
enum PendingReadCodingDecision {
    Ready(ReadCodingDecision),
    FileNameAlist(RetainedLispValue),
}

impl PendingReadCodingDecision {
    fn finish(self, eval: &Context) -> Result<ReadCodingDecision, Flow> {
        match self {
            Self::Ready(decision) => Ok(decision),
            Self::FileNameAlist(value) => Ok(
                match checked_file_read_coding_system(eval, *value.as_ref())? {
                    Some(name) => ReadCodingDecision::FileNameAlist(name),
                    None => ReadCodingDecision::Undecided,
                },
            ),
        }
    }
}

/// GNU's failed-open path can reach notfound with existing REPLACE text.
/// That text is already visible at its old point; no file bytes were read.
#[derive(Clone, Copy)]
enum EmptyFileCodingProbeSource<'a> {
    Read(&'a [u8]),
    FailedVisitExistingText,
}

struct EmptyFileCodingProbe<'a> {
    decision: ReadCodingDecision,
    bytes: std::borrow::Cow<'a, [u8]>,
}

fn decide_auto_coding_for_empty_insert_file_contents<'a>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: neovm_value::heap_types::LispString,
    source: EmptyFileCodingProbeSource<'a>,
    current_id: neovm_edit::buffer::BufferId,
    args: &[Value],
) -> Result<EmptyFileCodingProbe<'a>, Flow> {
    let bytes = match source {
        EmptyFileCodingProbeSource::Read(bytes) => bytes,
        EmptyFileCodingProbeSource::FailedVisitExistingText => &[],
    };
    let function = eval.visible_variable_value_or_nil("set-auto-coding-function");

    let saved_undo_list = {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        buf.get_undo_list()
    };
    eval.set_current_buffer_unrecorded(current_id)?;

    // GNU keeps the saved undo list in unwind_data across arbitrary Lisp and
    // GC while the buffer's own undo slot is temporarily t.
    let roots = eval.save_specpdl_roots();
    eval.push_specpdl_root(saved_undo_list);
    for arg in args {
        eval.push_specpdl_root(*arg);
    }
    let result = {
        let mut probe_host = EvalRawUnibyteProbeHost(eval);
        let Some(mut raw_probe) =
            neovm_edit::buffer::RawUnibyteCodingProbeGuard::enter(&mut probe_host, current_id)
        else {
            probe_host.restore_specpdl_roots(roots);
            return Err(signal("error", vec![Value::string("No current buffer")]));
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let eval: &mut neovm_eval::emacs_core::eval::Context = &mut raw_probe;
            if let Some(buf) = eval.edit.buffers.get_mut(current_id) {
                buf.set_undo_list(Value::T);
            }
            // GNU temporarily exposes the complete inserted file in the otherwise
            // empty destination (src/fileio.c:5023-5077). A head/tail probe here can
            // omit a coding footer in a file just over 4 KiB and changes callback SIZE.
            match source {
                EmptyFileCodingProbeSource::Read(bytes) => {
                    eval.edit
                        .buffers
                        .expose_empty_unibyte_buffer_bytes(current_id, bytes)
                        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
                    let _ = eval
                        .edit
                        .buffers
                        .goto_buffer_emacs_byte_pos(current_id, EmacsBytePos::new(0));
                }
                EmptyFileCodingProbeSource::FailedVisitExistingText => {
                    // GNU fileio.c:5025's assertion does not reject this release
                    // path. The callback sees existing bytes at the old point;
                    // decide_coding_unwind later moves ALL text back to the gap.
                }
            }

            let staged_revision = eval
                .edit
                .buffers
                .get(current_id)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
                .capture_content_revision();
            let auto = if !function.is_nil() && !bytes.is_empty() {
                let value = eval.apply(
                    function,
                    vec![
                        Value::heap_string(filename.clone()),
                        Value::fixnum(bytes.len() as i64),
                    ],
                )?;
                auto_coding_system_name(eval, value)?
            } else {
                None
            };
            // GNU calls the filename fallback while the raw text is still staged,
            // even when there was no auto-coding callback (fileio.c:5056-5070).
            let decision = if let Some(name) = auto {
                PendingReadCodingDecision::Ready(ReadCodingDecision::AutoCoding(name))
            } else {
                PendingReadCodingDecision::FileNameAlist(RetainedLispValue::from(
                    file_name_coding_for_insert_file_contents(
                        eval,
                        filename,
                        args.get(1).copied().unwrap_or(Value::NIL),
                        args.get(2).copied().unwrap_or(Value::NIL),
                        args.get(3).copied().unwrap_or(Value::NIL),
                        Value::NIL,
                    )?,
                ))
            };
            let buffer = eval
                .edit
                .buffers
                .get(current_id)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            // decide_coding_unwind moves the callback's resulting bytes back to the
            // gap and reports their new length. Borrow the original when text did
            // not change; property-only fontification must not force a full copy.
            // Lisp modification ticks can collide after buffer-swap-text, so only
            // the actual text owner and byte-content epoch can prove this reuse.
            let bytes = match source {
                EmptyFileCodingProbeSource::Read(bytes)
                    if staged_revision.matches_buffer(buffer) && !buffer.get_multibyte() =>
                {
                    std::borrow::Cow::Borrowed(bytes)
                }
                EmptyFileCodingProbeSource::Read(_)
                | EmptyFileCodingProbeSource::FailedVisitExistingText => {
                    std::borrow::Cow::Owned(buffer.dump_text_bytes())
                }
            };
            Ok((decision, bytes))
        }));
        // GNU's decide_coding_unwind runs even after a callback's nonlocal exit.
        // Delete staged bytes before exiting RawUnibyteCodingProbeGuard so the
        // guard sees an empty buffer and restores both BufferText and the slot.
        delete_staged_bytes_for_auto_coding_probe_unwind(&mut raw_probe, current_id);
        raw_probe.restore();
        finish_restore_after_auto_coding_probe(&mut probe_host, current_id, saved_undo_list);
        result
    };
    eval.restore_specpdl_roots(roots);
    match result {
        Ok(result) => {
            let (pending, bytes) = result?;
            Ok(EmptyFileCodingProbe {
                decision: pending.finish(eval)?,
                bytes,
            })
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// `(insert-file-contents FILENAME &optional VISIT BEG END REPLACE)`
///
/// Read file FILENAME and insert its contents into the current buffer
/// at point. Returns a list of `(FILENAME LENGTH)`. Mirrors GNU's
/// `Finsert_file_contents` (`src/fileio.c`).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_insert_file_contents(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_insert_file_contents_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_insert_file_contents_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("insert-file-contents", &args, 1)?;
    expect_max_args("insert-file-contents", &args, 5)?;

    let visit = args.get(1).is_some_and(|v| v.is_truthy());
    let replace_requested = args.get(4).is_some_and(|v| !v.is_nil());
    // GNU saves this before filename callbacks; preparation may set it even
    // when the retained descriptor subsequently yields no bytes.
    let old_deactivate_mark = RetainedLispValue::from(
        eval.builtin_var_value_by_name("deactivate-mark")
            .unwrap_or(Value::NIL),
    );
    // GNU decides this on entry (src/fileio.c:4125-4127), before a file name
    // handler gets to insert anything into the buffer.
    let empty_undo_list_p = eval
        .edit
        .buffers
        .current_buffer()
        .is_some_and(|buf| visit && buf.get_undo_list().is_nil() && buf.is_text_empty());

    // GNU refuses these before expanding the name or calling a file name
    // handler (src/fileio.c:4143-4147).
    {
        let current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        if visit && buf.base_buffer().is_some() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot do file visiting in an indirect buffer",
                )],
            ));
        }
        if neovm_edit::emacs_core::editfns::buffer_read_only_active_in_state(
            eval.variables(),
            &[],
            buf,
        ) {
            return Err(signal(
                LispCondition::BufferReadOnly,
                vec![Value::make_buffer(current_id)],
            ));
        }
    }

    let coding_val = eval.visible_variable_value_or_nil("coding-system-for-read");
    let coding_system_for_read = match coding_val.kind() {
        ValueKind::Nil => None,
        ValueKind::Symbol(id) => Some(id),
        ValueKind::String => coding_val
            .as_lisp_string()
            .map(|string| intern(&neovm_value::emacs_char::to_utf8_lossy(string.as_bytes()))),
        _ => None,
    };
    // GNU `Finsert_file_contents` runs `Fexpand_file_name` on the filename
    // first (dispatching the expand-file-name magic handler) before looking up
    // the insert-file-contents handler.
    let expanded = builtin_expand_file_name(eval, vec![args[0], Value::NIL])?;
    let resolved = resolve_filename_lisp_for_eval(eval, &expect_lisp_string_strict(&expanded)?);
    let mut handler_args = Vec::with_capacity(5);
    handler_args.push(Value::heap_string(resolved.clone()));
    handler_args.extend_from_slice(&args[1..]);
    // GNU calls the handler with the operation's full arglist (optional args
    // default to nil): insert-file-contents has arity 5.
    while handler_args.len() < 5 {
        handler_args.push(Value::NIL);
    }
    if let Some(result) = maybe_dispatch_resolved_file_handler(
        eval,
        "insert-file-contents",
        Some(&resolved),
        None,
        handler_args,
    )? {
        return finish_handled_insert_file_contents(
            eval,
            &resolved,
            result,
            visit,
            replace_requested,
            empty_undo_list_p,
        );
    }

    let mut current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
    {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        if visit
            && (!args.get(2).is_none_or(|v| v.is_nil()) || !args.get(3).is_none_or(|v| v.is_nil()))
        {
            return Err(signal(
                "error",
                vec![Value::string("Attempt to visit less than an entire file")],
            ));
        }
        if visit && !replace_requested && !buf.is_text_empty() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot do file visiting in a non-empty buffer",
                )],
            ));
        }
    }

    let begin = args
        .get(2)
        .filter(|value| !value.is_nil())
        .map(expect_file_offset)
        .transpose()?
        .unwrap_or(0);
    let requested_end = args
        .get(3)
        .filter(|value| !value.is_nil())
        .map(expect_file_offset)
        .transpose()?;
    let ordinary_insert = !visit && !replace_requested;
    let encoded_filename =
        RetainedLispValue::from(neovm_text::encoding::encode_file_name_in_context(
            eval,
            Value::heap_string(resolved.clone()),
        )?);
    let native_path =
        lisp_file_name_to_path_buf(&expect_lisp_string_strict(encoded_filename.as_ref())?);
    current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
    let read_end = requested_end.unwrap_or(i64::MAX).max(begin);
    let budget = if read_end > begin {
        neovm_text::encoding::FileReadBudget::Positive
    } else {
        neovm_text::encoding::FileReadBudget::Zero
    };
    let mut early_decoding = None;
    let mut early_decision = None;
    let mut contents_bytes = Vec::new();
    let (read_source, current_buffer_was_empty, mut multibyte) = match fs::File::open(native_path) {
        Ok(mut file) => {
            let metadata = file.metadata().map_err(|err| {
                signal_file_action_error_value(
                    err,
                    "Input file status",
                    Value::heap_string(resolved.clone()),
                )
            })?;
            if metadata.is_dir() {
                return Err(get_file_errno_data_from_errno(
                    crate::emacs_core::errno::Errno::new(libc::EISDIR),
                    "Read error",
                    vec![Value::heap_string(resolved.clone())],
                ));
            }
            let regular = metadata.is_file();
            if ordinary_insert && !regular && args.get(2).is_some_and(|value| !value.is_nil()) {
                return Err(signal(
                    LispCondition::FileError,
                    vec![
                        Value::string("can use a start position only in a regular file"),
                        Value::heap_string(resolved.clone()),
                    ],
                ));
            }
            let current_buffer_was_empty = eval
                .edit
                .buffers
                .get(current_id)
                .is_some_and(|buffer| buffer.is_text_empty());
            let mut multibyte = eval
                .edit
                .buffers
                .get(current_id)
                .is_none_or(|buffer| buffer.get_multibyte());
            // GNU nonempty destinations choose/setup their coding before preparation.
            // Only this bounded auto-coding probe may read the descriptor before hooks;
            // its bytes are never reused as the insertion payload.
            let mut file_position = FileReadPosition::AtStart;
            early_decision = if ordinary_insert && !current_buffer_was_empty {
                let (decision, position) = decide_nonempty_file_read_coding(
                    eval,
                    &mut file,
                    regular,
                    resolved.clone(),
                    &args,
                    begin,
                    read_end,
                )?;
                file_position = position;
                multibyte = eval
                    .edit
                    .buffers
                    .current_buffer()
                    .is_none_or(|buffer| buffer.get_multibyte());
                let coding = normalize_file_read_coding(
                    eval,
                    multibyte,
                    decision
                        .coding_system()
                        .unwrap_or_else(|| intern("undecided")),
                )?;
                early_decoding = Some(neovm_text::encoding::file_read_decoding_in_context(
                    eval, coding,
                ));
                Some(ReadCodingDecision::ForRead(coding.symbol()))
            } else {
                None
            };
            let mut empty_read_lock_rollback =
                neovm_edit::emacs_core::editfns::FileReadLockRollback::NotRequired;
            if ordinary_insert {
                // Seek BEFORE arbitrary Lisp, retaining this opened inode across rename
                // or unlink. st_size is only an estimate; omitted END reads the new EOF.
                if regular
                    && (args.get(2).is_some_and(|value| !value.is_nil())
                        || matches!(file_position, FileReadPosition::AutoProbed))
                {
                    file.seek(SeekFrom::Start(begin as u64)).map_err(|err| {
                        signal_file_action_error_value(
                            err,
                            "Setting file position",
                            Value::heap_string(resolved.clone()),
                        )
                    })?;
                }
                if matches!(budget, neovm_text::encoding::FileReadBudget::Positive) {
                    // Record the pre-prepare clean visiting state, as GNU's
                    // we_locked_file does. The before hook may change current buffer.
                    empty_read_lock_rollback =
                        neovm_edit::emacs_core::editfns::capture_file_read_lock_rollback(eval);
                    let at = eval
                        .edit
                        .buffers
                        .current_buffer()
                        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
                        .point_emacs_byte_pos();
                    neovm_edit::emacs_core::editfns::signal_before_insertion_at_emacs_byte_pos(
                        eval, at,
                    )?;
                }
                // Finsert_file_contents follows the live current buffer after prepare.
                current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
            }
            let read_result = eval.with_reclaim_suspended_for_os_wait(
                "fileio::insert_file_contents::read_to_end",
                |_token| {
                    if ordinary_insert {
                        (&mut file)
                            .take((read_end - begin) as u64)
                            .read_to_end(&mut contents_bytes)
                    } else {
                        file.read_to_end(&mut contents_bytes)
                    }
                },
            );
            if ordinary_insert && contents_bytes.is_empty() {
                // GNU fileio.c:5001-5005 does this before closing the descriptor or
                // reporting an I/O error. A preparation error never reaches here,
                // and a partial-read error must retain its nonempty-read effects.
                neovm_edit::emacs_core::editfns::rollback_empty_file_read_lock(
                    eval,
                    empty_read_lock_rollback,
                )?;
                let old = *old_deactivate_mark.as_ref();
                let current = eval
                    .builtin_var_value_by_name("deactivate-mark")
                    .unwrap_or(Value::NIL);
                if !neovm_value::value::eq_value(&current, &old) {
                    // GNU restores the existing current/default cell directly: no
                    // watcher call and no new automatic buffer-local binding. An
                    // unlock handler may have selected a different buffer.
                    eval.set_internal_after_watchers(
                        intern("deactivate-mark"),
                        old,
                        neovm_value::symbol::SetInternalBind::Unbind,
                    )?;
                }
                // Handler-aware unlock may run Lisp; follow its selected buffer just
                // as the subsequent GNU decode/late-coding phase does.
                current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
            }
            // Close after zero-read cleanup and before reporting read failure/decode.
            drop(file);
            read_result.map_err(|err| {
                signal_file_action_error_value(
                    err,
                    "Read error",
                    Value::heap_string(resolved.clone()),
                )
            })?;
            (
                NativeInsertFileRead::Opened(metadata),
                current_buffer_was_empty,
                multibyte,
            )
        }
        Err(error) if visit => {
            // GNU fileio.c:4194-4208 validates and Fsets the LIVE explicit
            // coding before notfound; watchers may change coding/current.
            let for_read = RetainedLispValue::from(
                eval.visible_variable_value_or_nil("coding-system-for-read"),
            );
            if !for_read.as_ref().is_nil() {
                checked_file_read_coding_system(eval, *for_read.as_ref())?;
                neovm_edit::emacs_core::edit_host::EditHost::set_variable(
                    eval,
                    Value::symbol(&WellKnown::BufferFileCodingSystem),
                    *for_read.as_ref(),
                )?;
            }
            current_id = current_buffer_id_or_error(&eval.edit.buffers)?;
            let buffer = eval
                .edit
                .buffers
                .get(current_id)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            let mtime_error = VisitedFileModtime::from_open_error(&error);
            (
                NativeInsertFileRead::NotFound { error, mtime_error },
                buffer.is_text_empty(),
                buffer.get_multibyte(),
            )
        }
        Err(error) => {
            return Err(signal_file_action_error_value(
                error,
                "Opening input file",
                Value::heap_string(resolved.clone()),
            ));
        }
    };
    let file_len = contents_bytes.len() as i64;
    let slice = if ordinary_insert {
        contents_bytes.as_slice()
    } else {
        if begin > file_len {
            return Err(signal(
                LispCondition::FileError,
                vec![
                    Value::string("Read error"),
                    Value::string("Bad address"),
                    Value::heap_string(resolved.clone()),
                ],
            ));
        }
        let end = requested_end.unwrap_or(file_len).min(file_len).max(begin);
        &contents_bytes[begin as usize..end as usize]
    };
    let mut coding_source = std::borrow::Cow::Borrowed(slice);
    if ordinary_insert && current_buffer_was_empty {
        multibyte = eval
            .edit
            .buffers
            .current_buffer()
            .is_none_or(|buffer| buffer.get_multibyte());
    }
    let decision = if let Some(decision) = early_decision {
        decision
    } else {
        match if matches!(&read_source, NativeInsertFileRead::NotFound { .. }) {
            let live = RetainedLispValue::from(
                eval.visible_variable_value_or_nil("coding-system-for-read"),
            );
            checked_file_read_coding_system(eval, *live.as_ref())?
        } else if ordinary_insert {
            file_read_coding_variable(eval)
        } else {
            coding_system_for_read
        } {
            Some(name) => ReadCodingDecision::ForRead(name),
            None if current_buffer_was_empty
                || matches!(&read_source, NativeInsertFileRead::NotFound { .. }) =>
            {
                let source = if current_buffer_was_empty {
                    EmptyFileCodingProbeSource::Read(slice)
                } else {
                    EmptyFileCodingProbeSource::FailedVisitExistingText
                };
                let probe = decide_auto_coding_for_empty_insert_file_contents(
                    eval,
                    resolved.clone(),
                    source,
                    current_id,
                    &args,
                )?;
                coding_source = probe.bytes;
                probe.decision
            }
            None => {
                let auto = decide_auto_coding_for_insert_file_contents(
                    eval,
                    resolved.clone(),
                    &contents_bytes,
                    begin as usize..begin as usize + slice.len(),
                    requested_end.map(|end| end as usize),
                )?;
                match auto {
                    Some(name) => ReadCodingDecision::AutoCoding(name),
                    None => {
                        match decide_file_name_coding_for_insert_file_contents(
                            eval,
                            resolved.clone(),
                            args.get(1).copied().unwrap_or(Value::NIL),
                            args.get(2).copied().unwrap_or(Value::NIL),
                            args.get(3).copied().unwrap_or(Value::NIL),
                            args.get(4).copied().unwrap_or(Value::NIL),
                        )? {
                            Some(name) => ReadCodingDecision::FileNameAlist(name),
                            None => ReadCodingDecision::Undecided,
                        }
                    }
                }
            }
        }
    };
    let signal_change_hooks = !visit || replace_requested;
    let hide_visited_file_name_during_replace = visit
        && replace_requested
        && eval.edit.buffers.get(current_id).is_some_and(|buffer| {
            buffer.full_emacs_byte_range() == buffer.accessible_emacs_byte_range()
        });
    let target = if replace_requested
        && matches!(&read_source, NativeInsertFileRead::NotFound { .. })
    {
        // No successful REPLACE preparation ran. When coding-system-for-read was
        // explicit the old text stays untouched; on the implicit probe path
        // decide_coding_unwind already deleted it into coding_source for
        // re-decoding. With zero file input, only staged bytes or a flushing
        // decoder physically insert output.
        let coding = normalize_file_read_coding(
            eval,
            multibyte,
            decision
                .coding_system()
                .unwrap_or_else(|| intern("undecided")),
        )?;
        neovm_text::encoding::FileDecodeTarget::PreparedInsert(
            current_id,
            neovm_text::encoding::file_read_decoding_in_context(eval, coding),
            neovm_text::encoding::FileReadBudget::Zero,
        )
    } else if replace_requested {
        neovm_text::encoding::FileDecodeTarget::Text
    } else if visit {
        neovm_text::encoding::FileDecodeTarget::Visit(current_id)
    } else {
        let coding = normalize_file_read_coding(
            eval,
            multibyte,
            decision
                .coding_system()
                .unwrap_or_else(|| intern("undecided")),
        )?;
        let decoding = early_decoding
            .unwrap_or_else(|| neovm_text::encoding::file_read_decoding_in_context(eval, coding));
        neovm_text::encoding::FileDecodeTarget::PreparedInsert(current_id, decoding, budget)
    };
    let contents = decode_insert_file_contents(
        eval,
        &coding_source,
        multibyte,
        decision.coding_system(),
        target,
    )?;
    let (coding, base_inserted_count, replace_point) = match contents {
        DecodedFileContents::Text {
            text,
            coding_system,
            produced_chars,
        } => {
            let decoded_char_count = if ordinary_insert
                || (visit && !replace_requested)
                || matches!(&read_source, NativeInsertFileRead::NotFound { .. })
            {
                produced_chars
            } else {
                text.schars() as i64
            };
            let net_inserted = if matches!(&read_source, NativeInsertFileRead::NotFound { .. }) {
                // A failed open never replaces the existing buffer with an
                // empty payload. total stayed zero, so no file after-change.
                if !text.as_bytes().is_empty() {
                    insert_prepared_file_contents(eval, current_id, &text, 0)?;
                }
                None
            } else if ordinary_insert {
                insert_prepared_file_contents(
                    eval,
                    current_id,
                    &text,
                    match budget {
                        neovm_text::encoding::FileReadBudget::Zero => 0,
                        neovm_text::encoding::FileReadBudget::Positive => produced_chars,
                    },
                )?;
                None
            } else {
                insert_file_contents_into_current_buffer_in_state(
                    eval,
                    current_id,
                    &text,
                    replace_requested,
                    signal_change_hooks,
                    hide_visited_file_name_during_replace,
                )?
            };
            match net_inserted {
                Some(replaced) => (coding_system, replaced.inserted_chars, Some(replaced.point)),
                None => (coding_system, decoded_char_count, None),
            }
        }
        DecodedFileContents::AlreadyInserted {
            coding_system,
            produced_chars,
        } => (coding_system, produced_chars, None),
    };
    let pipeline_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        complete_insert_file_visit(
            eval,
            empty_undo_list_p,
            visit.then(|| match &read_source {
                NativeInsertFileRead::Opened(metadata) => InsertFileVisitSource::Native {
                    filename: &resolved,
                    encoded_filename: &encoded_filename,
                    metadata,
                },
                NativeInsertFileRead::NotFound { mtime_error, .. } => {
                    InsertFileVisitSource::NotFound {
                        filename: &resolved,
                        encoded_filename: &encoded_filename,
                        mtime_error: *mtime_error,
                    }
                }
            }),
        )?;
        eval.set_variable("last-coding-system-used", Value::from_sym_id(coding));
        run_after_insert_file_pipeline(eval, visit, replace_requested, base_inserted_count)
    }));
    let inserted_char_count = match pipeline_result {
        Ok(Ok(inserted)) => inserted,
        Ok(Err(flow)) => {
            restore_file_replace_point(eval, replace_point)?;
            return Err(flow);
        }
        Err(panic) => {
            // Keep an internal Rust panic visible even if restoration signals.
            if let Err(restore_error) = restore_file_replace_point(eval, replace_point) {
                tracing::error!(
                    ?restore_error,
                    "point restoration failed during file replacement panic"
                );
            }
            std::panic::resume_unwind(panic);
        }
    };

    restore_file_replace_point(eval, replace_point)?;
    if let NativeInsertFileRead::NotFound { error, .. } = read_source {
        // Preserve the original open errno across all user callbacks. Their
        // errors/control exits above win before this delayed file error.
        return Err(signal_file_action_error_value(
            error,
            "Opening input file",
            Value::heap_string(resolved),
        ));
    }
    Ok(Value::list(vec![
        Value::heap_string(resolved),
        Value::fixnum(inserted_char_count),
    ]))
}

/// GNU's `coding-system-require-warning` for one write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteCodingWarning {
    /// Use a bound `coding-system-for-write` as-is.
    Silent,
    /// Confirm it with `select-safe-coding-system-function`.
    Confirm,
}

/// The installed `select-safe-coding-system-function`, if any.
///
/// Carrying the symbol in the `Present` variant makes "call the selector"
/// unrepresentable without a callable target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteCodingSelector {
    Absent,
    Present(neovm_value::intern::SymId),
}

/// A coding-system value read from a buffer slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodingValue {
    /// Lisp nil.
    Unset,
    /// A coding-system symbol.
    Coding(neovm_value::intern::SymId),
}

/// How `buffer-file-coding-system` is bound for this buffer.
///
/// GNU distinguishes a buffer-local binding from the inherited default with
/// `Flocal_variable_p`; a local nil is still a local binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferCodingSlot {
    /// No buffer-local binding; the value is inherited from the default.
    Inherited(CodingValue),
    /// A buffer-local binding exists (its value may be nil).
    Local(CodingValue),
}

impl BufferCodingSlot {
    /// The coding GNU's `val` starts from, or `fallback` for nil (Neo's
    /// platform default; GNU keeps nil and decides it in the selector).
    fn chosen(self, fallback: neovm_value::intern::SymId) -> neovm_value::intern::SymId {
        match self {
            BufferCodingSlot::Inherited(CodingValue::Coding(coding))
            | BufferCodingSlot::Local(CodingValue::Coding(coding)) => coding,
            BufferCodingSlot::Inherited(CodingValue::Unset)
            | BufferCodingSlot::Local(CodingValue::Unset) => fallback,
        }
    }
}

/// GNU `enable-multibyte-characters` for this buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferMultibyte {
    Multibyte,
    Unibyte,
}

/// Why GNU's `choose_write_coding_system` forces raw-text output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForceRawTextReason {
    /// src/fileio.c:5389-5393: `enable-multibyte-characters` is nil and
    /// `buffer-file-coding-system` is nil or not buffer-local.
    UnibyteBufferWithoutLocalCoding,
    /// src/fileio.c:5416-5423: the selected coding's type is `raw_text`.
    RawTextCodingType,
}

/// GNU's `!using_default_coding` end-of-line inheritance
/// (src/fileio.c:5437-5443), applied before the raw-text conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferDefaultEol {
    /// The chosen coding came from the buffer default itself
    /// (`using_default_coding`), or that default is nil: no step.
    Settled,
    /// Inherit PARENT's concrete end-of-line type when the chosen coding has
    /// none.
    InheritFrom(neovm_value::intern::SymId),
}

/// What one `choose_write_coding_system` call must do next.
///
/// Computed once from [`WriteCodingInput`]; the write path then matches it
/// exhaustively to run the selector and/or `raw_text_coding_system`
/// (src/fileio.c:5450).  Variants that call the selector carry its symbol, so
/// a selector call without a callable selector does not typecheck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteCodingChoice {
    /// `coding-system-for-write` is used as-is.
    BoundDirect(neovm_value::intern::SymId),
    /// `coding-system-for-write` is confirmed with `(t CODING)`.
    BoundConfirmed {
        coding: neovm_value::intern::SymId,
        selector: neovm_value::intern::SymId,
    },
    /// The selector is skipped and CODING is converted with
    /// `raw_text_coding_system`.
    ForcedRawText {
        reason: ForceRawTextReason,
        coding: neovm_value::intern::SymId,
        eol: BufferDefaultEol,
    },
    /// CODING is used directly.
    Selected {
        coding: neovm_value::intern::SymId,
        eol: BufferDefaultEol,
    },
    /// The selector is asked with CODING as its default.
    SelectWithDefault {
        coding: neovm_value::intern::SymId,
        selector: neovm_value::intern::SymId,
        eol: BufferDefaultEol,
    },
}

/// Where the buffer path's coding came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteCodingSource {
    /// `coding-system-for-write` is bound.
    Bound {
        coding: neovm_value::intern::SymId,
        warning: WriteCodingWarning,
    },
    /// The buffer's `buffer-file-coding-system` supplies CHOSEN.
    Buffer {
        chosen: neovm_value::intern::SymId,
        class: neovm_text::emacs_core::coding::WriteCodingClass,
    },
}

/// The evaluator-independent inputs of GNU's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WriteCodingInput {
    source: WriteCodingSource,
    selector: WriteCodingSelector,
    multibyte: BufferMultibyte,
    slot: BufferCodingSlot,
    /// GNU `BVAR (&buffer_defaults, buffer_file_coding_system)`.
    buffer_default: CodingValue,
}

/// GNU `choose_write_coding_system`'s decision table as one exhaustive match
/// (src/fileio.c:5383-5450).
fn decide_write_coding(input: WriteCodingInput) -> WriteCodingChoice {
    match input.source {
        WriteCodingSource::Bound { coding, warning } => match (warning, input.selector) {
            (WriteCodingWarning::Silent, _) => WriteCodingChoice::BoundDirect(coding),
            (WriteCodingWarning::Confirm, WriteCodingSelector::Absent) => {
                WriteCodingChoice::BoundDirect(coding)
            }
            (WriteCodingWarning::Confirm, WriteCodingSelector::Present(selector)) => {
                WriteCodingChoice::BoundConfirmed { coding, selector }
            }
        },
        WriteCodingSource::Buffer { chosen, class } => {
            // GNU's `using_default_coding` is set only when a nil
            // `buffer-file-coding-system` was replaced by the buffer default.
            let using_default = match input.slot {
                BufferCodingSlot::Inherited(_) | BufferCodingSlot::Local(CodingValue::Unset) => {
                    true
                }
                BufferCodingSlot::Local(CodingValue::Coding(_)) => false,
            };
            let eol = match (using_default, input.buffer_default) {
                (false, CodingValue::Coding(parent)) => BufferDefaultEol::InheritFrom(parent),
                (true, _) | (false, CodingValue::Unset) => BufferDefaultEol::Settled,
            };
            // (a) unibyte with no usable local coding, then (b) a raw-text
            // coding type on the chosen value.
            let forced = match (input.multibyte, input.slot) {
                (BufferMultibyte::Unibyte, BufferCodingSlot::Inherited(_))
                | (BufferMultibyte::Unibyte, BufferCodingSlot::Local(CodingValue::Unset)) => {
                    Some(ForceRawTextReason::UnibyteBufferWithoutLocalCoding)
                }
                (BufferMultibyte::Unibyte, BufferCodingSlot::Local(CodingValue::Coding(_)))
                | (BufferMultibyte::Multibyte, BufferCodingSlot::Inherited(_))
                | (BufferMultibyte::Multibyte, BufferCodingSlot::Local(_)) => None,
            }
            .or(match class {
                neovm_text::emacs_core::coding::WriteCodingClass::RawText => {
                    Some(ForceRawTextReason::RawTextCodingType)
                }
                neovm_text::emacs_core::coding::WriteCodingClass::Selectable => None,
            });
            match forced {
                Some(reason) => WriteCodingChoice::ForcedRawText {
                    reason,
                    coding: chosen,
                    eol,
                },
                None => match input.selector {
                    WriteCodingSelector::Present(selector) => {
                        WriteCodingChoice::SelectWithDefault {
                            coding: chosen,
                            selector,
                            eol,
                        }
                    }
                    WriteCodingSelector::Absent => WriteCodingChoice::Selected {
                        coding: chosen,
                        eol,
                    },
                },
            }
        }
    }
}

/// GNU's `!using_default_coding` step: inherit the buffer default's concrete
/// end-of-line type when the chosen coding does not fix one.
fn inherit_buffer_default_eol(
    mgr: &neovm_text::emacs_core::coding::CodingSystemManager,
    coding: neovm_value::intern::SymId,
    eol: BufferDefaultEol,
) -> neovm_value::intern::SymId {
    match eol {
        BufferDefaultEol::Settled => coding,
        BufferDefaultEol::InheritFrom(parent) => {
            neovm_text::emacs_core::coding::coding_inherit_eol_type(
                mgr,
                coding,
                neovm_text::emacs_core::coding::EolParent::Coding(parent),
            )
        }
    }
}

// GNU DEFVAR `Vbuffer_file_coding_system`: every write-region coding decision
// reads it; the spelling is a fixed DEFSYM id, not a per-read intern.
static BUFFER_FILE_CODING_SYSTEM: WellKnown = WellKnown::BufferFileCodingSystem;

fn select_write_region_coding_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: neovm_edit::buffer::BufferId,
    from: Value,
    to: Value,
    filename: Value,
) -> Result<neovm_text::encoding::RuntimeCodingSystem, Flow> {
    let symbol_mode = eval.symbol_mode();
    if native_auto_save_active(eval) && !buffer_file_is_auto_save_file(eval, buffer_id) {
        // GNU5355: do not invoke a selector or use coding-system-for-write.
        return Ok(neovm_text::encoding::RuntimeCodingSystem::from_symbol(
            intern("utf-8-emacs-unix"),
        ));
    }
    let fallback = resolve_write_coding_system_symbol(eval, buffer_id, WriteCodingFallback::Utf8);
    // GNU `choose_write_coding_system': a bound `coding-system-for-write' is
    // used as is, and only confirmed with the selector -- restricted to it,
    // `(t CODING)' -- when `coding-system-require-warning' asks for that.
    // Asking the selector anyway scanned every character of the text for
    // every candidate coding system on each write.
    let for_write = coding_system_value_to_symbol(
        &eval.visible_variable_value_or_nil("coding-system-for-write"),
    );
    let require_warning = eval
        .visible_variable_value_or_nil("coding-system-require-warning")
        .is_truthy();
    // Every choice ends in GNU's `coding_inherit_eol_type (val, Qnil)': an
    // alias resolves to its coding system and an undecided end-of-line type
    // becomes the system's, which `last-coding-system-used' then reports
    // (`utf-8' -> `utf-8-unix', `latin-1' -> `iso-latin-1-unix').
    let finish = |eval: &neovm_eval::emacs_core::eval::Context,
                  symbol: neovm_value::intern::SymId| {
        let resolved = neovm_text::emacs_core::coding::coding_inherit_eol_type_unix(
            &eval.coding_systems(),
            Value::from_sym_id(symbol),
            eval.symbol_mode(),
        );
        neovm_text::encoding::RuntimeCodingSystem::from_symbol(
            resolved.as_symbol_id(symbol_mode).unwrap_or(symbol),
        )
    };
    let selector = eval.visible_variable_value_or_nil("select-safe-coding-system-function");
    let selector = match selector.as_symbol_id(symbol_mode) {
        Some(id) if eval.obarray().fboundp_id(id) => WriteCodingSelector::Present(id),
        _ => WriteCodingSelector::Absent,
    };
    let warning = match require_warning {
        true => WriteCodingWarning::Confirm,
        false => WriteCodingWarning::Silent,
    };
    // GNU reads the buffer slot with BVAR and asks Flocal_variable_p whether
    // it is buffer-local; the inherited default alone does not count.
    let slot_value = eval
        .edit
        .buffers
        .get(buffer_id)
        .and_then(|buf| buf.buffer_local_value("buffer-file-coding-system"))
        .and_then(|value| coding_system_value_to_symbol(&value))
        .map(CodingValue::Coding)
        .unwrap_or(CodingValue::Unset);
    let slot = match eval
        .edit
        .buffers
        .get(buffer_id)
        .is_some_and(|buf| buf.has_buffer_local_by_sym_id(BUFFER_FILE_CODING_SYSTEM.id()))
    {
        true => BufferCodingSlot::Local(slot_value),
        false => BufferCodingSlot::Inherited(slot_value),
    };
    let multibyte = match eval
        .edit
        .buffers
        .get(buffer_id)
        .is_some_and(|buf| buf.get_multibyte())
    {
        true => BufferMultibyte::Multibyte,
        false => BufferMultibyte::Unibyte,
    };
    let buffer_default = eval
        .buffer_default_value_fixed(&BUFFER_FILE_CODING_SYSTEM)
        .and_then(|value| coding_system_value_to_symbol(&value))
        .map(CodingValue::Coding)
        .unwrap_or(CodingValue::Unset);
    let source = match for_write {
        Some(bound) => WriteCodingSource::Bound {
            coding: bound,
            warning,
        },
        None => {
            let chosen = slot.chosen(fallback);
            WriteCodingSource::Buffer {
                chosen,
                class: neovm_text::emacs_core::coding::classify_write_coding_symbol(
                    &eval.coding_systems(),
                    chosen,
                ),
            }
        }
    };
    let choice = decide_write_coding(WriteCodingInput {
        source,
        selector,
        multibyte,
        slot,
        buffer_default,
    });
    // GNU `choose_write_coding_system` delegates a non-raw selection to
    // `select-safe-coding-system-function`.  Among other safety checks, the
    // Lisp selector calls `find-auto-coding` on the exact region, so a
    // `coding:` declaration in generated Lisp takes precedence over the
    // inherited platform default.  A bound coding is confirmed with the
    // restricted `(t CODING)` default; a buffer-default selection passes
    // CODING itself as the default.  A forced raw-text selection skips the
    // selector and is converted by `raw_text_coding_system` (fileio.c:5450).
    let (selected, selected_eol) = match choice {
        WriteCodingChoice::BoundDirect(coding) => return Ok(finish(eval, coding)),
        WriteCodingChoice::Selected { coding, eol } => {
            let coding = inherit_buffer_default_eol(&eval.coding_systems(), coding, eol);
            return Ok(finish(eval, coding));
        }
        WriteCodingChoice::ForcedRawText { coding, eol, .. } => {
            let coding = inherit_buffer_default_eol(&eval.coding_systems(), coding, eol);
            let raw = neovm_text::emacs_core::coding::raw_text_coding_system(
                &eval.coding_systems(),
                coding,
            );
            return Ok(finish(eval, raw));
        }
        WriteCodingChoice::BoundConfirmed { coding, selector } => (
            eval.funcall_general(
                Value::from_sym_id(selector),
                vec![
                    from,
                    to,
                    Value::list(vec![Value::T, Value::symbol(coding)]),
                    Value::NIL,
                    filename,
                ],
            )?,
            BufferDefaultEol::Settled,
        ),
        WriteCodingChoice::SelectWithDefault {
            coding,
            selector,
            eol,
        } => (
            eval.funcall_general(
                Value::from_sym_id(selector),
                vec![from, to, Value::symbol(coding), Value::NIL, filename],
            )?,
            eol,
        ),
    };
    let selected_id = selected
        .as_symbol_id(symbol_mode)
        .ok_or_else(|| signal(LispCondition::CodingSystemError, vec![selected]))?;
    let selected_name = resolve_sym(selected_id);
    if !eval.coding_systems().is_known_or_derived(selected_name) {
        return Err(signal(LispCondition::CodingSystemError, vec![selected]));
    }
    let selected_id = inherit_buffer_default_eol(&eval.coding_systems(), selected_id, selected_eol);
    Ok(finish(eval, selected_id))
}

/// `(write-region START END FILENAME &optional APPEND VISIT LOCKNAME MUSTBENEW)`
///
/// Write the region between START and END to FILENAME. If START is
/// nil, writes the entire buffer. Mirrors GNU `Fwrite_region`
/// (`src/fileio.c`).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_write_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_write_region_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_write_region_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("write-region", &args, 3)?;
    expect_max_args("write-region", &args, 7)?;
    // The complete native write owns these roots: annotation collection,
    // coding selection and post-annotation cleanup can all call Lisp/GC.
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    for argument in args {
        eval.push_specpdl_root(*argument);
    }
    let call = prepare_write_region_call(eval, &args)?;
    if let Some(result) = dispatch_write_region_handler(eval, &args, &call)? {
        return Ok(result);
    }

    // GNU `write_region` (fileio.c:5582-5594): once no handler took the
    // operation, save the current buffer's restriction, drop its labeled
    // restrictions and, for START = nil, widen. Every exit restores the
    // saved restriction, an annotation function's signal included; the
    // current buffer is deliberately NOT restored (GNU leaves a buffer an
    // annotation function selected current when it signals).
    let mut restriction = neovm_eval::emacs_core::eval::RestrictionScope::enter(eval);
    let result = write_region_without_handler(
        restriction.context(),
        &args,
        call.filename,
        call.resolved,
        call.visit,
        call.lock_name,
        call.mustbenew_is_excl,
    );
    restriction.finish(result)
}

// Shared native entry preamble. Both the Lisp subr and auto_save_1 reach
// the canonical file-name-handler boundary without consulting the mutable
// Lisp write-region function cell. All auto-save targets use this same entry.
struct WriteRegionCall {
    filename: Value,
    resolved: LispString,
    visit: WriteRegionVisit,
    lock_name: Value,
    mustbenew_is_excl: bool,
}

fn prepare_write_region_call(eval: &mut Context, args: &[Value]) -> Result<WriteRegionCall, Flow> {
    let symbol_mode = eval.symbol_mode();
    let expanded = builtin_expand_file_name(eval, vec![args[2], Value::NIL])?;
    eval.push_specpdl_root(expanded);
    let resolved = resolve_filename_lisp_for_eval(eval, &expect_lisp_string_strict(&expanded)?);
    root_native_string_properties(eval, &resolved);
    let mustbenew = args.get(6).copied().unwrap_or(Value::NIL);
    let mustbenew_is_excl = mustbenew
        .as_symbol_name(symbol_mode)
        .is_some_and(|name| name == "excl");
    // GNU confirms overwrite after FILENAME expansion, before VISIT expansion.
    if !mustbenew.is_nil() && !mustbenew_is_excl {
        barf_or_query_if_file_exists(eval, &resolved, false, "overwrite", true, true)?;
    }
    let visit =
        WriteRegionVisit::from_lisp(eval, args.get(4).copied().unwrap_or(Value::NIL), expanded)?;
    // GNU selects LOCKNAME before the handler, annotation and coding phases.
    // An explicit object is neither expanded nor reconstructed.
    let lock_name = args
        .get(5)
        .copied()
        .filter(|name| !name.is_nil())
        .unwrap_or_else(|| visit.file_name());
    eval.push_specpdl_root(lock_name);
    Ok(WriteRegionCall {
        filename: expanded,
        resolved,
        visit,
        lock_name,
        mustbenew_is_excl,
    })
}

fn dispatch_write_region_handler(
    eval: &mut Context,
    args: &[Value],
    call: &WriteRegionCall,
) -> Result<Option<Value>, Flow> {
    let operation = Value::symbol("write-region");
    // VISIT expansion and overwrite confirmation can mutate FILENAME. GNU
    // selects its handler from the live Value after those callbacks; the
    // separate native-path snapshot is not the handler's authority.
    let mut handler = {
        let filename = eval.expect_lisp_string(call.filename)?;
        find_file_name_handler_lisp_for_eval(eval, filename, operation)
    };
    // GNU's fallback lookup uses the original string VISIT argument; its
    // expanded value is retained separately for LOCKNAME and visiting state.
    if handler.is_nil()
        && let Some(visit) = args
            .get(4)
            .and_then(|value| value.as_lisp_string())
            .cloned()
    {
        handler = find_file_name_handler_lisp_for_eval(eval, &visit, operation);
    }
    if handler.is_nil() {
        return Ok(None);
    }
    let mut full_args = Vec::with_capacity(8);
    full_args.push(operation);
    full_args.extend_from_slice(args);
    full_args.resize(8, Value::NIL);
    full_args[3] = call.filename;
    full_args[6] = call.lock_name;
    let result = eval.funcall_general(handler, full_args)?;
    // GNU's handled branch still commits visiting state in whatever buffer
    // the handler leaves current. Errors/original throws leave before here.
    if let Some(visited) = call.visit.visited_file() {
        let current = current_buffer_id_or_error(&eval.edit.buffers)?;
        finish_write_region_visit(eval, current, visited);
    }
    Ok(Some(result))
}

fn finish_write_region_visit(eval: &mut Context, current: BufferId, visited: Value) {
    let _ = eval.edit.buffers.set_buffer_modified_flag(current, false);
    if let Some(buffer) = eval.edit.buffers.get_mut(current) {
        let saved_size = i64::try_from(buffer.total_char_len().get()).unwrap_or(i64::MAX);
        buffer.set_buffer_local("buffer-saved-size", Value::fixnum(saved_size));
    }
    let _ = eval.edit.buffers.set_buffer_file_name(current, visited);
}

/// The native half of `write-region`, run inside the caller's
/// `RestrictionScope`.
fn write_region_without_handler(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
    filename: Value,
    resolved: LispString,
    visit: WriteRegionVisit,
    lock_name: Value,
    mustbenew_is_excl: bool,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    if let Some(current) = eval.edit.buffers.current_buffer_id() {
        let _ = eval.edit.buffers.clear_buffer_labeled_restrictions(current);
        if args[0].is_nil() {
            neovm_edit::emacs_core::buffer::builtin_widen_0(eval)?;
        }
    }
    let resolved_path = lisp_file_name_to_path_buf(&resolved);
    // GNU `Fwrite_region`:
    //   open_flags |= EQ (mustbenew, Qexcl) ? O_EXCL
    //               : !NILP (append) ? 0 : O_TRUNC;
    // `excl` forces an exclusive create (O_EXCL) that takes precedence over
    // APPEND; a pre-existing file then yields EEXIST -> `file-already-exists`.
    let append_mode = if mustbenew_is_excl {
        FileWriteMode::Excl
    } else {
        match args.get(3) {
            Some(value) if value.is_fixnum() || value.is_char() => {
                FileWriteMode::Seek(expect_file_offset(value)? as u64)
            }
            Some(value) if value.is_truthy() => FileWriteMode::Append,
            _ => FileWriteMode::Truncate,
        }
    };
    let current_id = current_buffer_id_or_error(&eval.edit.buffers)?;

    if visit.visited_file().is_some() {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        if buf.base_buffer().is_some() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot do file visiting in an indirect buffer",
                )],
            ));
        }
    }

    // GNU builds annotations before coding-system selection and before opening
    // the destination (`src/fileio.c:5596-5627`).  The resulting plan owns the
    // exact source choice and already-interspersed character stream.
    let prepared = prepare_write_region(
        eval,
        current_id,
        args[0],
        args.get(1).copied().unwrap_or(Value::NIL),
    )?;
    let content = prepared.content.clone();
    // A coding selector can remove the original buffer/annotation string's
    // properties and collect. Root the materialized snapshot's own interval
    // values until encoding and cleanup finish, not only the original text.
    root_native_string_properties(eval, &content);

    // GNU `Fwrite_region` runs the chosen coding system through
    // `Fcheck_coding_system`; an explicit but unknown `coding-system-for-write`
    // (e.g. `utf-8-sig`) signals `coding-system-error` before anything is
    // written.  Validate it here so we don't silently produce an empty file.
    let coding_for_write = eval.visible_variable_value_or_nil("coding-system-for-write");
    if !(native_auto_save_active(eval)
        && !buffer_file_is_auto_save_file(eval, prepared.source.coding_buffer()))
        && !coding_for_write.is_nil()
        && let Some(symbol) = coding_for_write.as_symbol_id(symbol_mode)
        && !neovm_text::encoding::RuntimeCodingSystem::from_symbol(symbol)
            .is_registered(eval.coding_systems())
    {
        return Err(signal(
            LispCondition::CodingSystemError,
            vec![coding_for_write],
        ));
    }

    let (coding_from, coding_to) = prepared.source.coding_bounds();

    // --- Encode using GNU's complete write-coding selection protocol. ---
    // The Lisp selector detects content declarations such as the
    // `utf-8-emacs-unix` trailer emitted for generated Lisp files.
    let coding_system = select_write_region_coding_system(
        eval,
        prepared.source.coding_buffer(),
        coding_from,
        coding_to,
        filename,
    )?;
    let encoded =
        neovm_text::encoding::encode_file_region_in_context(eval, content, coding_system)?;

    // GNU `write_region' locks LOCKNAME after coding-system selection and
    // keeps that lock scoped to the native open/write/close operation.  The
    // buffer may already own the lock from its first modification; re-locking
    // our own file is intentionally idempotent.
    let file_locked = if native_auto_save_active(eval) {
        false
    } else {
        super::filelock::lock_file(eval, lock_name)?;
        true
    };

    // --- Write encoded bytes and handle fsync ---
    let write_result = (|| {
        let file = write_bytes_to_file_with_mode(
            encoded.bytes(),
            &resolved_path,
            append_mode,
            native_write_creation_mode(eval),
        )
        .map_err(|err| {
            // GNU `Fwrite_region` reports *any* open failure via
            // `report_file_errno ("Opening output file", filename, open_errno)`
            // (fileio.c:5656) — the action is always "Opening output file",
            // never "Writing to" (which GNU reserves for `a_write` errors).
            // `get_file_errno_data` then handles errno specially: a MUSTBENEW
            // =`excl` collision is EEXIST -> `(file-already-exists "File exists"
            // FILENAME)` (action omitted), ENOENT -> `file-missing`, etc.
            signal_file_action_error_value(err, "Opening output file", filename)
        })?;

        // fsync after write unless write-region-inhibit-fsync is non-nil.
        let inhibit_fsync = eval
            .visible_variable_value_or_nil("write-region-inhibit-fsync")
            .is_truthy();
        if !native_auto_save_active(eval) && !inhibit_fsync {
            file.sync_all()
                .map_err(|err| signal_file_action_error_value(err, "Writing to", filename))?;
        }
        drop(file);

        let visiting_modtime = if visit.visited_file().is_some() {
            let meta = std::fs::metadata(&resolved_path)
                .map_err(|err| signal_file_action_error_value(err, "Writing to", filename))?;
            let mtime = meta
                .modified()
                .map_err(|err| signal_file_action_error_value(err, "Writing to", filename))?;
            let timestamp =
                UnixTimestamp::try_from(mtime).map_err(|TimestampError::OutOfRange| {
                    crate::emacs_core::timefns::time_error_overflow()
                })?;
            Some((
                timestamp.seconds(),
                timestamp.nanoseconds() as i32,
                meta.len() as i64,
            ))
        } else {
            None
        };
        Ok::<_, Flow>(visiting_modtime)
    })();

    // GNU runs the post-annotation callback after the native write and before
    // unwinding back to the original buffer (`src/fileio.c:5804-5823`).  An
    // open error occurs before that phase and therefore skips the callback.
    let post_annotation_result = if write_result.is_ok() {
        prepared.run_post_annotation_functions(eval)
    } else {
        eval.restore_current_buffer_if_live(current_id);
        Ok(())
    };

    // Always attempt the matching unlock, including write and annotation
    // cleanup errors. Preserve the primary write error first, then the post
    // annotation error, if cleanup also fails.
    let unlock_result = if file_locked {
        super::filelock::unlock_file(eval, lock_name)
    } else {
        Ok(Value::NIL)
    };
    let visiting_modtime = match (write_result, post_annotation_result, unlock_result) {
        (Err(write_error), _, _) => return Err(write_error),
        (Ok(_), Err(annotation_error), _) => return Err(annotation_error),
        (Ok(_), Ok(_), Err(unlock_error)) => return Err(unlock_error),
        (Ok(visiting_modtime), Ok(_), Ok(_)) => visiting_modtime,
    };

    // GNU5836 reads the flag AFTER annotation/cleanup callbacks.
    let auto_saving_into_visited_file =
        native_auto_save_active(eval) && buffer_file_is_auto_save_file(eval, current_id);
    if let Some(visit_path) = visit.visited_file() {
        finish_write_region_visit(eval, current_id, visit_path);
        // GNU `write_region` (`src/fileio.c:5839-5845`): the native visiting
        // branch unconditionally sets `update_mode_lines = 14`, unlike the
        // file-name-handler branch (`src/fileio.c:5572-5579`) and the quiet
        // non-visiting branch (`src/fileio.c:5848-5857`).
        eval.request_mode_line_update(
            neovm_eval::emacs_core::eval::ModeLineUpdateTarget::AllBuffers,
        );
        if let Some((sec, nsec, size)) = visiting_modtime
            && let Some(buf) = eval.edit.buffers.get_mut(current_id)
        {
            buf.set_visited_file_modtime(VisitedFileModtime::Known { sec, nsec });
            buf.set_modtime_size(Some(size));
        }
    }

    if auto_saving_into_visited_file
        && (visit.visited_file().is_some() || !visit.reports_completion())
    {
        if visit.visited_file().is_none() && !visit.reports_completion() {
            let _ = eval
                .edit
                .buffers
                .set_buffer_modified_flag(current_id, false);
        }
        super::filelock::unlock_file(eval, lock_name)?;
    }

    eval.set_variable(
        "last-coding-system-used",
        Value::symbol(encoded.coding_system()),
    );
    if !native_auto_save_active(eval) && visit.reports_completion() && !eval.noninteractive() {
        let completion =
            WriteRegionCompletion::from_append_argument(args.get(3).copied().unwrap_or(Value::NIL));
        neovm_eval::emacs_core::builtins::builtin_message(
            eval,
            &[
                Value::string(completion.message_format()),
                visit.file_name(),
            ],
        )?;
    }
    Ok(Value::NIL)
}

// ===========================================================================
// Auto-save support
// ===========================================================================

// `make-auto-save-file-name' is not here.  GNU has no C version: it is
// `(defun make-auto-save-file-name () ...)' at lisp/files.el:7699, over
// `auto-save-file-name-transforms', and it only RETURNS a name -- setting
// `buffer-auto-save-file-name' is `auto-save-mode's job (lisp/files.el),
// and C only reads the field (`BVAR (b, auto_save_file_name)',
// src/fileio.c:6406-6408), which is also the gate Fdo_auto_save applies
// to every buffer.  do-auto-save therefore never names a buffer.

fn native_auto_save_active(eval: &Context) -> bool {
    matches!(
        eval.auto_save_native_write_policy(),
        AutoSaveNativeWritePolicy::Active { .. }
    )
}

fn native_write_creation_mode(eval: &Context) -> u32 {
    match eval.auto_save_native_write_policy() {
        AutoSaveNativeWritePolicy::Active { creation_mode } => creation_mode,
        AutoSaveNativeWritePolicy::Ordinary { .. } => DEFAULT_FILE_CREATION_MODE,
    }
}

fn set_auto_save_mode_bits(eval: &mut Context, mode: u32) {
    let next = match eval.auto_save_native_write_policy() {
        AutoSaveNativeWritePolicy::Active { .. } => AutoSaveNativeWritePolicy::Active {
            creation_mode: mode,
        },
        AutoSaveNativeWritePolicy::Ordinary { .. } => AutoSaveNativeWritePolicy::Ordinary {
            preserved_mode: mode,
        },
    };
    eval.replace_auto_save_native_write_policy(next);
}

fn buffer_file_is_auto_save_file(eval: &Context, buffer: BufferId) -> bool {
    let Some(buffer) = eval.edit.buffers.get(buffer) else {
        return false;
    };
    // GNU Fstring_equal accepts symbols, including nil, as their names.
    let nil_name = LispString::from_utf8("nil");
    buffer.file_name_lisp_string().unwrap_or(&nil_name)
        == buffer
            .auto_save_file_name_lisp_string()
            .unwrap_or(&nil_name)
}

struct AutoSaveNativeScope<'owner> {
    eval: &'owner mut Context,
}

impl<'owner> AutoSaveNativeScope<'owner> {
    fn enter(eval: &'owner mut Context) -> Self {
        let mode = match eval.auto_save_native_write_policy() {
            AutoSaveNativeWritePolicy::Active { creation_mode } => creation_mode,
            AutoSaveNativeWritePolicy::Ordinary { preserved_mode } => preserved_mode,
        };
        eval.replace_auto_save_native_write_policy(AutoSaveNativeWritePolicy::Active {
            creation_mode: mode,
        });
        Self { eval }
    }

    fn context(&mut self) -> &mut Context {
        self.eval
    }
}

impl Drop for AutoSaveNativeScope<'_> {
    fn drop(&mut self) {
        let mode = match self.eval.auto_save_native_write_policy() {
            AutoSaveNativeWritePolicy::Active { creation_mode } => creation_mode,
            AutoSaveNativeWritePolicy::Ordinary { preserved_mode } => preserved_mode,
        };
        // GNU do_auto_save_unwind ALWAYS clears auto_saving. A nested call
        // must not restore an outer active flag or stale prior mode bits.
        self.eval
            .replace_auto_save_native_write_policy(AutoSaveNativeWritePolicy::Ordinary {
                preserved_mode: mode,
            });
    }
}

/// The permission bits GNU `auto_save_1` (src/fileio.c:6249-6273) stores in
/// `auto_save_mode_bits`, which `write_region` then passes to open(2) for
/// the auto-save file.
///
/// They are the visited file's modes plus owner read/write ("make sure we can
/// overwrite it later"), so an auto-save file never grants more access than
/// the file it backs up.  A buffer without a visited file, or whose visited
/// file does not exist yet, gets the ordinary 0666.  The umask still applies,
/// and an auto-save file that already exists keeps its own modes.
fn auto_save_creation_mode(
    eval: &mut Context,
    visited_file: Option<&LispString>,
) -> Result<u32, Flow> {
    let Some(visited_file) = visited_file else {
        return Ok(DEFAULT_FILE_CREATION_MODE);
    };
    // `emacs_fstatat (AT_FDCWD, filename, &st, 0)`, which follows symlinks.
    let modes = match stat_file_modes(&lisp_file_name_to_path_buf(visited_file), false) {
        Ok(modes) => Some(i64::from(modes)),
        // "Remote files don't cooperate with fstatat": GNU then asks
        // `file-modes`, and keeps 0666 unless the answer is a fixnum.
        Err(_) => auto_save_file_modes(eval, visited_file)?,
    };
    Ok(modes.map_or(DEFAULT_FILE_CREATION_MODE, |modes| {
        ((modes | 0o600) & 0o777) as u32
    }))
}

/// GNU `Ffile_modes (filename, Qnil)` (src/fileio.c:3644-3664), as
/// `auto_save_1` calls it: the file name handler's answer when there is one,
/// otherwise a stat that follows symlinks.
///
/// A failed stat is nil only for ENOENT and ENOTDIR; any other errno (EACCES,
/// ELOOP...) signals (`file_metadata_errno`, src/fileio.c:325-336), and
/// `Fdo_auto_save` then writes nothing for that buffer.  This port's
/// `file-modes` answers nil for every failed stat, so it cannot be called
/// here: an unreadable private file would get a 0666 auto-save file.
fn auto_save_file_modes(
    eval: &mut Context,
    visited_file: &LispString,
) -> Result<Option<i64>, Flow> {
    let absname = expand_and_dir_to_file_lisp_for_file_predicate(eval, visited_file)?;
    let operation = Value::symbol("file-modes");
    let handler = find_file_name_handler_lisp_for_eval(eval, &absname, operation);
    if !handler.is_nil() {
        let modes = eval.funcall_general(
            handler,
            vec![operation, Value::heap_string(absname), Value::NIL],
        )?;
        return Ok(modes.as_fixnum());
    }
    match stat_file_modes(&lisp_file_name_to_path_buf(&absname), false) {
        Ok(modes) => Ok(Some(i64::from(modes))),
        Err(err)
            if matches!(
                crate::emacs_core::errno::Errno::from_io(&err).get(),
                0 | libc::ENOENT | libc::ENOTDIR
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(signal_file_action_error_value(
            err,
            "Getting attributes",
            Value::heap_string(absname),
        )),
    }
}

/// GNU `auto_save_1` (src/fileio.c:6249-6273): compute native auto-save mode
/// bits, then call the canonical Rust write-region primitive directly with
/// seven arguments. Lisp's mutable write-region function cell is bypassed;
/// its canonical handlers/coding/annotations/native policy are preserved.
fn auto_save_1(eval: &mut Context) -> Result<(), Flow> {
    set_auto_save_mode_bits(eval, DEFAULT_FILE_CREATION_MODE);
    let visited_file = eval
        .edit
        .buffers
        .current_buffer()
        .and_then(|buffer| buffer.file_name_lisp_string().cloned());
    let creation_mode = auto_save_creation_mode(eval, visited_file.as_ref())?;
    // A file-modes callback may have recursively cleared the active flag.
    set_auto_save_mode_bits(eval, creation_mode);
    // GNU reads the current buffer slot after modes callbacks. Do not capture
    // an old target or preexpand it before the canonical native primitive.
    let target = eval
        .edit
        .buffers
        .current_buffer()
        .map(|buffer| buffer.auto_save_file_name_value())
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let visit = if eval
        .visible_variable_value_or_nil("auto-save-visited-file-name")
        .is_nil()
    {
        Value::symbol("lambda")
    } else {
        Value::T
    };
    let args = vec![
        Value::NIL,
        Value::NIL,
        target,
        Value::NIL,
        visit,
        Value::NIL,
        Value::NIL,
    ];
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    for argument in &args {
        eval.push_specpdl_root(*argument);
    }
    builtin_write_region_slice(eval, &args).map(|_| ())
}

/// Batch `message1` text. GNU prints this on stderr (`xdisp.c:12591`).
fn auto_save_say(eval: &mut neovm_eval::emacs_core::eval::Context, text: &str) {
    let _ = eval.funcall_general(Value::symbol("message"), vec![Value::string(text)]);
}

/// GNU `fileio.c:6446-6447`: skip while a positive failure time is less than
/// 1200 s old. The comparison is strict. `recorded <= 0` never skips.
pub(crate) fn auto_save_failure_blocks(recorded: i64, now: i64) -> bool {
    recorded > 0 && now.saturating_sub(recorded) < 1200
}

/// GNU `fileio.c:6488-6489`: record `after` when the attempt took more than
/// 60 s. Equality at 60 does not record.
pub(crate) fn auto_save_failure_time_after_attempt(before: i64, after: i64) -> Option<i64> {
    if after.saturating_sub(before) > 60 {
        Some(after)
    } else {
        None
    }
}

fn auto_save_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn read_minibuffer_auto_raise(eval: &mut Context) -> Value {
    eval.visible_runtime_variable_value_by_id(intern("minibuffer-auto-raise"))
        .ok()
        .flatten()
        .unwrap_or(Value::NIL)
}

fn set_minibuffer_auto_raise(eval: &mut Context, value: Value) -> Result<(), Flow> {
    eval.set_internal_after_watchers(
        intern("minibuffer-auto-raise"),
        value,
        neovm_value::symbol::SetInternalBind::Set,
    )
}

/// GNU's shrink arm (`fileio.c:6464-6474`): restore `minibuffer_auto_raise`
/// for the message, then force it off, set `save_length` to -1, and
/// `Fsleep_for` 1. The caller's post-hook value is put back before return
/// because this function has no `do_auto_save_unwind` specpdl entry.
fn auto_save_disable_for_shrink(
    eval: &mut Context,
    buf_id: neovm_edit::buffer::BufferId,
    buffer_name: Value,
    raise_at_entry: Value,
    raise_after_hook: Value,
) -> Result<(), Flow> {
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    eval.push_specpdl_root(buffer_name);
    eval.push_specpdl_root(raise_at_entry);
    eval.push_specpdl_root(raise_after_hook);
    set_minibuffer_auto_raise(eval, raise_at_entry)?;
    let said = eval.funcall_general(
        Value::symbol("message"),
        vec![
            Value::string(
                "Buffer %s has shrunk a lot; auto save disabled in that buffer until next real save",
            ),
            buffer_name,
        ],
    );
    if let Err(err) = said {
        set_minibuffer_auto_raise(eval, raise_after_hook)?;
        return Err(err);
    }
    set_minibuffer_auto_raise(eval, Value::NIL)?;
    if let Some(buf) = eval.edit.buffers.get_mut(buf_id) {
        buf.set_buffer_local("buffer-saved-size", Value::fixnum(-1));
    }
    let slept = eval.funcall_general(Value::symbol("sleep-for"), vec![Value::fixnum(1)]);
    set_minibuffer_auto_raise(eval, raise_after_hook)?;
    slept.map(|_| ())
}

/// GNU `ring_bell` (src/terminal.c:56-79), the direct call `auto_save_error`
/// makes (src/fileio.c:6239).
///
/// A non-nil `ring-bell-function` is called with no arguments while the
/// variable is set to nil: GNU assigns the C variable WITHOUT specbind, so a
/// failing function leaves it nil and cannot loop through itself; the original
/// value is restored only when the call returns normally, and an error from
/// the function propagates to the caller. With no function, GNU calls the
/// selected terminal's `ring_bell_hook`; Neomacs has no terminal bell hook,
/// and a batch frame has none either, so that arm is a no-op. This is NOT
/// `ding` / `bitch_at_user` (src/dispnew.c:6875-6887): it never writes BEL to
/// stdout and never signals the keyboard-macro `user-error`.
fn ring_bell(eval: &mut Context) -> Result<(), Flow> {
    // GNU reads and writes the C variable Vring_bell_function, which carries
    // the CURRENT binding of the special variable: a dynamic `let` writes it
    // through specbind, and a buffer-local value is swapped in for the current
    // buffer (src/terminal.c:56-75). Read the dynamic value visible in the
    // current buffer; a defvar'd variable cannot be lexically shadowed, so no
    // lexical-env lookup applies.
    let symbol = intern("ring-bell-function");
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    let function = eval
        .visible_runtime_variable_value_by_id(symbol)
        .ok()
        .flatten()
        .unwrap_or(Value::NIL);
    if function.is_nil() {
        return Ok(());
    }
    eval.push_specpdl_root(function);
    // Set THAT binding to nil, without specbind: a failing function must
    // leave the binding nil so the next auto-save error cannot re-enter it,
    // and the assignment happens even while a let/buffer-local binding is
    // current (src/terminal.c:56-75). Restore only on a normal return, so an
    // error from the function propagates.
    eval.set_internal_after_watchers(
        symbol,
        Value::NIL,
        neovm_value::symbol::SetInternalBind::Set,
    )?;
    let result = eval.funcall_general(function, Vec::new());
    if result.is_ok() {
        eval.set_internal_after_watchers(
            symbol,
            function,
            neovm_value::symbol::SetInternalBind::Set,
        )?;
    }
    result.map(|_| ())
}

/// GNU `auto_save_error` (src/fileio.c:6233-6245), the handler
/// `Fdo_auto_save` gives `internal_condition_case`: ring the bell, then
/// display the error as an `auto-save` warning of level `:error`, "Auto-saving
/// BUFFER: MESSAGE", where BUFFER is the current buffer, the one being
/// auto-saved.  An error raised by the warning itself escapes `do-auto-save`,
/// as in GNU.
///
/// `display-warning` is Lisp, autoloaded from warnings.el as in GNU.  A bare
/// `Context` that has not loaded the Lisp layer has no way to display it, and
/// drops the report.
fn auto_save_error(eval: &mut Context, flow: &Flow) -> Result<(), Flow> {
    let Some(sig) = flow.as_signal() else {
        return Ok(());
    };
    // `ring_bell (XFRAME (selected_frame))` (src/fileio.c:6239), called
    // DIRECTLY: this is not `ding`, which would write BEL to stdout in batch
    // and signal a keyboard-macro user-error.
    ring_bell(eval)?;
    if !eval.obarray().fboundp("display-warning") {
        return Ok(());
    }
    // The error object and the message are fresh heap values that must
    // survive the allocations of `error-message-string` and `format`.
    let roots = eval.save_specpdl_roots();
    let result = (|| {
        let error_data = neovm_value::error::make_signal_binding_value(sig);
        eval.push_specpdl_root(error_data);
        let error_message =
            neovm_eval::emacs_core::print::builtin_error_message_string(eval, vec![error_data])?;
        eval.push_specpdl_root(error_message);
        let format_string = Value::string("Auto-saving %s: %s");
        eval.push_specpdl_root(format_string);
        let buffer_name = eval
            .edit
            .buffers
            .current_buffer()
            .map_or(Value::NIL, |buf| buf.name_value());
        // GNU fileio.c:6234-6245 calls CALLN (Fformat, ...) DIRECTLY from C,
        // so advice on `format` never applies to this message. Call the
        // implementation directly (the same function the format subr runs).
        let message = neovm_eval::emacs_core::builtins::builtin_format_slice(
            eval,
            &[format_string, buffer_name, error_message],
        )?;
        eval.funcall_general(
            Value::symbol("display-warning"),
            vec![Value::symbol("auto-save"), message, Value::symbol(":error")],
        )?;
        Ok(())
    })();
    eval.restore_specpdl_roots(roots);
    result
}

/// `(do-auto-save &optional NO-MESSAGE CURRENT)` -> nil
///
/// Auto-save all buffers that need it.
/// Open GNU's `auto-save-list-file-name` stream (`Fdo_auto_save`,
/// `fileio.c:6367-6392`).
///
/// The name is expanded; while `run-hooks` is non-nil ("Don't try to create
/// the directory when shutting down Emacs", `fileio.c:6375`) a missing
/// parent directory is made with `(make-directory DIR 'parents)` under
/// `auto_saving_dir_umask` 077 -- errors swallowed by
/// `internal_condition_case_1` (`fileio.c:6379-6383`) -- and the file is
/// truncate-created, like `fopen (listfile, "w")`.  A non-string variable,
/// a signaling expand, or an open failure gives `None`: GNU's `NULL`
/// stream, which silently disables pass-0 recording.  Closing happens at
/// drop, which runs on every exit from `builtin_do_auto_save` like GNU's
/// `do_auto_save_unwind`.

fn open_auto_save_list_file_stream(eval: &mut Context) -> Result<Option<std::fs::File>, Flow> {
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();
    let name = eval
        .builtin_var_value_by_name("auto-save-list-file-name")
        .and_then(|value| value.as_lisp_string().cloned());
    let Some(name) = name else {
        return Ok(None);
    };
    // GNU `Fexpand_file_name (Vauto_save_list_file_name, Qnil)` is NOT under
    // the condition-case: a signaling name propagates out of `do-auto-save`.
    let listfile_val = builtin_expand_file_name(eval, vec![Value::heap_string(name), Value::NIL])?;
    eval.push_specpdl_root(listfile_val);
    let Some(listfile) = listfile_val.as_lisp_string().cloned() else {
        return Ok(None);
    };
    // GNU gates the directory creation on `Vrun_hooks' (`fileio.c:6374`):
    // an internal C flag holding the symbol `run-hooks', nil only while
    // `shut_down_emacs' runs and during early startup.  It is NOT the
    // Elisp `run-hooks' variable -- `let'-binding that changes nothing.
    // `ShutdownPhase::Dying' is Neomacs' name for the shut-down state.
    if eval.shutdown_phase != ShutdownPhase::Dying {
        let dir = eval
            .funcall_general(
                Value::symbol("file-name-directory"),
                vec![Value::heap_string(listfile.clone())],
            )
            .ok()
            .filter(|value| !value.is_nil());
        if let Some(dir_val) = dir {
            eval.push_specpdl_root(dir_val);
        }
        let dir_exists = dir
            .as_ref()
            .map(|dir| {
                eval.funcall_general(Value::symbol("file-directory-p"), vec![dir.clone()])
                    .map(|value| value.is_truthy())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !dir_exists && let Some(dir) = dir {
            // `do_auto_save_make_dir' (fileio.c:6297-6306): 077 around the
            // funcall, cleared on the normal return and by `do_auto_save_eh'
            // (:6308-6313) on error -- a funcall returns Flow errors instead
            // of longjmping, so this clear covers both arms.
            eval.replace_auto_saving_dir_umask(0o77);
            let made = eval.funcall_general(Value::symbol("make-directory"), vec![dir, Value::T]);
            eval.replace_auto_saving_dir_umask(0);
            // Any error leaves the umask cleared and the walk continues
            // without the directory.
            let _ = made;
        }
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    Ok(std::fs::File::create(lisp_file_name_to_path_buf(&listfile)).ok())
}

/// If NO-MESSAGE is non-nil, suppress the "Auto-saving..." message.
/// If CURRENT is non-nil, only auto-save the current buffer.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn builtin_do_auto_save(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_do_auto_save_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_do_auto_save_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("do-auto-save", &args, 0)?;
    expect_max_args("do-auto-save", &args, 2)?;

    // Keep saved Lisp values (old echo message, saved quit-flag, saved
    // minibuffer-auto-raise) GC-rooted across `auto-save-hook`, file-name
    // handlers, `auto_save_1`, and `sit-for`, with unwind-safe RAII cleanup
    // matching GNU's `Vmessage_stack` / `pop_message_unwind`.
    let mut roots = NativeFileRoots::enter(eval);
    let eval = roots.context();

    // GNU `Fdo_auto_save` (`fileio.c:6344-6351`): a live minibuffer forces
    // silence, then `push_message` remembers a non-empty echo message.
    // `auto-save-no-message` is not read here; the command loop passes it
    // as NO-MESSAGE (`keyboard.c:2902`, `:2970`).
    let mut no_message = args.first().is_some_and(|v| v.is_truthy());
    if eval.minibuffers().depth() > 0 {
        no_message = true;
    }
    let old_message = if no_message {
        None
    } else {
        let msg = eval.current_message_value();
        if let Some(value) = msg {
            eval.push_specpdl_root(value);
        }
        msg
    };
    // File-local stand-in for GNU's `auto_save_error_occurred`. It is
    // cleared at the start of each call and read only to suppress
    // "Auto-saving...done" (`fileio.c:6388`, `:6505`).
    let mut auto_saved = false;
    let mut auto_save_error_occurred = false;
    let current_only = args.get(1).is_some_and(|v| v.is_truthy());
    // GNU `old` (`fileio.c:6333`) is the buffer current at entry, before
    // the hook. A shrink `continue` does not restore it. A real save does
    // (`:6482`). There is no `record_unwind_current_buffer`.
    let old_buffer = eval.edit.buffers.current_buffer_id();

    // GNU `Fdo_auto_save` (`fileio.c:6353-6356`): ordinarily don't quit within
    // auto-save, without making it impossible to quit if hung in I/O. Restored
    // only on normal return (`fileio.c:6512`). Save THIS owner's projected
    // `quit-flag` and overwrite strictly THIS owner's quit state to `nil`, so
    // `quit-flag` reads `nil` inside `auto-save-hook` (#18052 r6 F5) while
    // never erasing or stealing a `ParallelActive` peer's pending `QuitRequest`
    // (#18052 SF2).
    let saved_quit_flag = eval.quit_flag_value();
    eval.overwrite_owned_quit_flag(Value::NIL);
    eval.push_specpdl_root(saved_quit_flag);

    // GNU `Fdo_auto_save` runs this before inspecting or snapshotting any
    // buffer, so edits made by the hook belong to this auto-save pass.  Use
    // the same safe named-hook boundary as the command loop: one broken hook
    // is reported and removed without suppressing the remaining functions.
    // `auto-save-hook` is a fixed GNU DEFSYM; this save path runs per
    // auto-save and previously re-interned the spelling.
    static AUTO_SAVE_HOOK: WellKnown = WellKnown::AutoSaveHook;
    // GNU snapshots `minibuffer_auto_raise` before the hook (`fileio.c:6340`)
    // and again after it, for the unwind (`:6384`). The shrink message
    // temporarily restores the pre-hook value (`:6466`).
    let raise_at_entry = read_minibuffer_auto_raise(eval);
    eval.push_specpdl_root(raise_at_entry);
    eval.safe_run_hook_if_bound(AUTO_SAVE_HOOK.id())?;
    let raise_after_hook = read_minibuffer_auto_raise(eval);
    eval.push_specpdl_root(raise_after_hook);

    // GNU6387 enables native auto-save policy only after the normal hook.
    let mut native_scope = AutoSaveNativeScope::enter(eval);
    let eval = native_scope.context();

    // GNU opens the auto-save list stream after the hook and before the
    // passes (`fileio.c:6367-6392`); the unwind closes it on every exit.
    let mut list_file_stream = open_auto_save_list_file_stream(eval)?;

    // GNU `Fdo_auto_save` walks the LIVE buffer alist twice
    // (`fileio.c:6402`): pass 0 saves every buffer whose auto-save file
    // name has no `write-region' file-name-handler -- pure C writes in
    // GNU, so no Lisp runs -- and pass 1 saves every still-eligible buffer
    // (`fileio.c:6438-6440`: the handler gate applies only in pass 0),
    // including handler buffers whose `write-region' dispatch may run
    // arbitrary Lisp. Handler Lisp only
    // ever observes a completed handler-less pass: a buffer it kills was
    // saved first (if it was handler-less), and a buffer it appends is
    // visited by the still-running pass 1. `FOR_EACH_LIVE_BUFFER`
    // (`buffer.h:1329`) follows retained cons links; neither a Vec
    // snapshot nor a seen-set implements that walk, so reuse the
    // kill-emacs unlock walk's cursor (`BufferListCursor`,
    // `command_loop.rs`).
    let write_region = Value::symbol("write-region");
    for do_handled_files in [false, true] {
        let cursor = eval.edit.buffers.buffer_list_cursor();
        for buf_id in cursor {
            // GNU records every pass-0 visit that has an auto-save name in
            // the list stream FIRST (`fileio.c:6409-6426`): before the
            // current-only, indirect, modification, saved-size and handler
            // gates.  A handler-routed, unmodified or indirect buffer is
            // still recorded; a buffer without an auto-save name never is.
            // The entry is the visited file name (or an empty line) and the
            // auto-save name, and write errors are ignored like GNU's
            // unchecked `fwrite'/`putc'.
            if !do_handled_files
                && let Some(stream) = list_file_stream.as_mut()
                && let Some(buf) = eval.edit.buffers.get(buf_id)
                && let Some(name) = buf.auto_save_file_name_lisp_string()
            {
                let visited = buf.file_name_lisp_string();
                let _ = stream.write_all(visited.map(|f| f.as_bytes()).unwrap_or_default());
                let _ = stream.write_all(b"\n");
                let _ = stream.write_all(name.as_bytes());
                let _ = stream.write_all(b"\n");
            }
            // GNU fileio.c:6409-6411 checks CURRENT-ONLY against the buffer
            // current at each visit -- the hook may have changed it -- never
            // against an entry snapshot.
            if current_only && eval.edit.buffers.current_buffer_id() != Some(buf_id) {
                continue;
            }
            // Gather info from the buffer (immutable borrow)
            let (auto_save_name, file_name, content_len, buffer_name, saved_size) = {
                let Some(buf) = eval.edit.buffers.get(buf_id) else {
                    continue;
                };

                // Skip indirect buffers
                if buf.base_buffer().is_some() {
                    continue;
                }

                // GNU requires `save_length` to be a fixnum >= 0
                // (`fileio.c:6436-6437`): a negative value is the shrink-a-lot
                // disable, cleared only by a real save, and a non-fixnum
                // disables saving the same way.  GNU has no space-name skip:
                // internal buffers reach this gate only when something gave
                // them an auto-save name.
                let saved_size = buf
                    .get_buffer_local("buffer-saved-size")
                    .and_then(|value| value.as_fixnum());
                if !saved_size.is_some_and(|n| n >= 0) {
                    continue;
                }

                // Buffer must be modified since last auto-save
                // (modified_tick > autosave_modified_tick means unsaved changes)
                if buf.autosave_modified_tick() >= buf.modified_tick() {
                    continue;
                }

                // Buffer must actually be modified
                if !buf.is_modified() {
                    continue;
                }

                // GNU fileio.c:6408 gates every buffer on
                // `STRINGP (BVAR (b, auto_save_file_name))' before anything
                // else: a buffer with no auto-save name is skipped -- never
                // written, and never NAMED here.  Naming is `auto-save-mode's
                // job (lisp/files.el); do-auto-save only reads the field.  The
                // Rust subr used to invent `#*buffer*#' names for file-less
                // buffers (DIVERGENCES.md 152), which made buffer-modified-p
                // answer `autosaved' where GNU answers t.
                let auto_name = buf.auto_save_file_name_lisp_string().cloned();
                if auto_name.is_none() {
                    continue;
                }
                let visit_name = buf.file_name_lisp_string().cloned();
                (
                    auto_name,
                    visit_name,
                    // GNU `save_length` is `Z - BEG` in characters
                    // (`fileio.c:6481`), not the byte length of the auto-save file.
                    buf.total_char_len().get() as i64,
                    buf.name_value(),
                    saved_size,
                )
            };

            // GNU auto_save_1 always passes auto_save_file_name to Fwrite_region.
            // auto-save-visited-file-name changes VISIT (lambda/t), not this name.
            // The name also selects the pass (`fileio.c:6438-6440`): only pass
            // without handlers skips a buffer whose auto-save name has a
            // `write-region' handler. Pass 1 re-examines every still-eligible
            // buffer, including handler-less buffers created during pass 0's
            // saves, so a late buffer is not left unsaved.
            let Some(auto_save_name) = auto_save_name else {
                continue;
            };
            let has_write_region_handler =
                !find_file_name_handler_lisp_for_eval(eval, &auto_save_name, write_region).is_nil();
            if !do_handled_files && has_write_region_handler {
                continue;
            }

            // GNU `fileio.c:6446-6448`: a recent failure (recorded when the
            // attempt itself took more than 60 s) skips this buffer for 1200 s.
            // The time lives on the buffer (`buffer.h`), not in a process map.
            let now = auto_save_unix_secs();
            let failure = eval
                .edit
                .buffers
                .get(buf_id)
                .map(|buf| buf.auto_save_failure_time())
                .unwrap_or(0);
            if auto_save_failure_blocks(failure, now) {
                continue;
            }

            // Shrink-a-lot (`fileio.c:6450-6474`) runs before the progress
            // line and does not count as a save. `4*(Z-BEG) < 3*save_length`
            // is `(growth_factor) * size < (growth_factor - 1) * save_length`
            // with `growth_factor = 4` and `Z - BEG` in characters. A non-nil
            // NO-MESSAGE skips the whole conjunction, so the save proceeds and
            // `save_length` is not -1.
            // GNU `set_buffer_internal (b)` (`fileio.c:6453`) happens before
            // the shrink test and stays in effect through that arm. The
            // shrink `continue` does not restore `old`. `old` is restored
            // only after a real save (`:6482`). The variable read therefore
            // sees b's buffer-local value (`:6454`).
            eval.set_current_buffer_unrecorded(buf_id)?;
            let include_big_deletions = eval
                .builtin_var_value_by_name("auto-save-include-big-deletions")
                .is_some_and(|value| value.is_truthy());
            let shrunk = !include_big_deletions
                && saved_size.is_some_and(|saved| saved > 5000)
                && saved_size.is_some_and(|saved| (content_len as i128) * 4 < (saved as i128) * 3)
                && file_name.is_some()
                && !no_message;
            if shrunk {
                auto_save_disable_for_shrink(
                    eval,
                    buf_id,
                    buffer_name,
                    raise_at_entry,
                    raise_after_hook,
                )?;
                continue;
            }

            // GNU makes the buffer current, runs `auto_save_1` under
            // `internal_condition_case (auto_save_1, Qt, auto_save_error)`, marks
            // the buffer auto-saved whether or not that succeeded, and selects
            // OLD again (`set_buffer_internal`, src/fileio.c:6453 and 6478-6482).
            // A `file-modes` handler therefore runs in the buffer being
            // auto-saved.  An error while reading the visited file's modes (a
            // stat failing with EACCES, a handler signaling) or while writing
            // abandons this buffer's write and is reported as a warning; the pass
            // goes on with the next buffer, and this one is not retried before
            // its next change.
            eval.set_current_buffer_unrecorded(buf_id)?;
            // GNU prints the progress line once, before the first attempt,
            // including an attempt that then signals (`fileio.c:6476-6478`).
            if !auto_saved && !no_message {
                auto_save_say(eval, "Auto-saving...");
            }
            let before_secs = auto_save_unix_secs();
            let result = match auto_save_1(eval) {
                Err(flow) if flow.is_signal() => {
                    auto_save_error_occurred = true;
                    auto_save_error(eval, &flow)
                }
                other => other,
            };
            // GNU `internal_condition_case` (`fileio.c:6478`) returns only when
            // `auto_save_1` or `auto_save_error` returns. A signal from the
            // handler (`ring_bell`, `display-warning`) leaves `Fdo_auto_save`
            // before the mark, the `save_length` store, and `set_buffer_internal
            // (old)` (`:6479-6482`). The failure-time store at `:6488` is in
            // that same tail.
            result?;
            let _ = eval.edit.buffers.set_buffer_auto_saved(buf_id);
            if let Some(buf) = eval.edit.buffers.get_mut(buf_id) {
                let saved_size = buf.total_char_len().get() as i64;
                buf.set_buffer_local("buffer-saved-size", Value::fixnum(saved_size));
            }
            // GNU restores `old` after a handler that returned (`fileio.c:6482`).
            // The shrink arm never gets here.
            if let Some(old_buffer) = old_buffer {
                eval.restore_current_buffer_if_live(old_buffer);
            }
            // GNU `fileio.c:6488-6489`: an attempt that spans more than 60 s
            // is treated as an NFS timeout and suppresses retries for 1200 s.
            // A fast success does not clear a previous timestamp. Lisp
            // `set-buffer-auto-saved` and `clear-buffer-auto-save-failure` do.
            let after_secs = auto_save_unix_secs();
            if let Some(recorded) = auto_save_failure_time_after_attempt(before_secs, after_secs) {
                if let Some(buf) = eval.edit.buffers.get_mut(buf_id) {
                    buf.set_auto_save_failure_time(recorded);
                }
            }
            auto_saved = true;
        }
    }

    // GNU `Fdo_auto_save` ends with `record_auto_save`, regardless of whether
    // any buffer needed writing. Keeping the record at the primitive boundary
    // also makes direct Lisp calls and idle-triggered calls obey the same
    // "new input is required before another automatic pass" invariant.
    eval.command_loop_mut().last_auto_save_input_events = eval.num_nonmacro_input_events();

    // GNU `fileio.c:6496-6509`, after `record_auto_save`. An old echo
    // message is restored after `sit-for` via `restore_message` ->
    // `message3_nolog` (`xdisp.c:13482`: literal text, no %-formatting, no
    // duplicate `*Messages*` log); otherwise a clean pass prints the done
    // line. An `auto_save_error` leaves the warning in place.
    if auto_saved && !no_message {
        if let Some(old) = old_message {
            let _ = eval.funcall_general(Value::symbol("sit-for"), vec![Value::fixnum(1)]);
            let _ = neovm_eval::emacs_core::builtins::display_message_nolog(eval, old);
        } else if !auto_save_error_occurred {
            auto_save_say(eval, "Auto-saving...done");
        }
    }

    // GNU `fileio.c:6512`: restore `Vquit_flag` on normal return only (via
    // owner-scoped overwrite so a `ParallelActive` peer's press is preserved).
    eval.overwrite_owned_quit_flag(saved_quit_flag);

    Ok(Value::NIL)
}

/// The production auto-save upcall: the exact canonical `do-auto-save` body.
///
/// Eval's shutdown and command-loop boundaries reach this through the
/// eval-owned `AutoSaveHooks` table, which core installs at construction.
/// The Lisp arguments arrive with absent optionals already resolved to nil.
fn canonical_do_auto_save(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    no_message: Value,
    current: Value,
) -> EvalResult {
    builtin_do_auto_save_slice(eval, &[no_message, current])
}

static CANONICAL_AUTO_SAVE_HOOKS: neovm_eval::emacs_core::eval::auto_save_hooks::AutoSaveHooks =
    neovm_eval::emacs_core::eval::auto_save_hooks::AutoSaveHooks::new(canonical_do_auto_save);

/// The one canonical auto-save descriptor core publishes in its eval hook set.
pub fn canonical_auto_save_hooks()
-> &'static neovm_eval::emacs_core::eval::auto_save_hooks::AutoSaveHooks {
    &CANONICAL_AUTO_SAVE_HOOKS
}

// ===========================================================================
// Bootstrap variables
// ===========================================================================

pub fn register_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
    let temporary_file_directory = std::env::temp_dir().to_string_lossy().to_string();
    obarray.seed_value("file-name-coding-system", Value::NIL);
    obarray.make_special("file-name-coding-system");
    obarray.seed_value("default-file-name-coding-system", Value::NIL);
    obarray.make_special("default-file-name-coding-system");
    obarray.seed_value("set-auto-coding-for-load", Value::NIL);
    obarray.make_special("set-auto-coding-for-load");
    obarray.seed_value("file-name-handler-alist", Value::NIL);
    obarray.make_special("file-name-handler-alist");
    // fileio.c:6856-6944 DEFVAR_LISP cluster, all initialized to nil.
    obarray.define_special_variable("set-auto-coding-function", Value::NIL);
    obarray.define_c_hook_variable("after-insert-file-functions");
    obarray.define_c_hook_variable("write-region-annotate-functions");
    obarray.define_special_variable("write-region-post-annotation-function", Value::NIL);
    obarray.define_special_variable("write-region-annotations-so-far", Value::NIL);
    obarray.seed_value("inhibit-file-name-handlers", Value::NIL);
    obarray.make_special("inhibit-file-name-handlers");
    obarray.seed_value("inhibit-file-name-operation", Value::NIL);
    obarray.make_special("inhibit-file-name-operation");
    obarray.seed_value("directory-abbrev-alist", Value::NIL);
    obarray.make_special("directory-abbrev-alist");
    obarray.seed_value("auto-save-list-file-name", Value::NIL);
    obarray.make_special("auto-save-list-file-name");
    obarray.seed_value("auto-save-list-file-prefix", Value::NIL);
    obarray.make_special("auto-save-list-file-prefix");
    obarray.seed_value("auto-save-visited-file-name", Value::NIL);
    obarray.make_special("auto-save-visited-file-name");
    // fileio.c:6944 DEFVAR_LISP, init nil.
    obarray.define_special_variable("auto-save-include-big-deletions", Value::NIL);
    obarray.seed_value("small-temporary-file-directory", Value::NIL);
    obarray.make_special("small-temporary-file-directory");
    obarray.seed_value("auto-save-file-name-transforms", Value::NIL);
    obarray.make_special("auto-save-file-name-transforms");
    obarray.seed_value(
        "temporary-file-directory",
        Value::string(temporary_file_directory),
    );
    obarray.make_special("temporary-file-directory");

    // Backup-related variables
    obarray.seed_value("make-backup-files", Value::T);
    obarray.make_special("make-backup-files");
    obarray.seed_value("backup-inhibited", Value::NIL);
    obarray.make_special("backup-inhibited");
    obarray.seed_value("version-control", Value::NIL);
    obarray.make_special("version-control");
    obarray.seed_value("backup-directory-alist", Value::NIL);
    obarray.make_special("backup-directory-alist");
    // files.el: defvar for vc-hooks.el and locate-dominating-file
    obarray.seed_value(
        "locate-dominating-stop-dir-regexp",
        Value::string(r"\`\(?:[\\/][\\/][^\\/]+[\\/]\|/\(?:net\|afs\|\.\.\.\)/\)\'"),
    );
    obarray.make_special("locate-dominating-stop-dir-regexp");
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod auto_save_failure_time_tests {
    use super::{auto_save_failure_blocks, auto_save_failure_time_after_attempt};

    #[test]
    fn auto_save_failure_time_skip_is_strictly_under_1200s() {
        assert!(!auto_save_failure_blocks(0, 5_000));
        assert!(!auto_save_failure_blocks(-4, 5_000));
        assert!(auto_save_failure_blocks(1_000, 1_000));
        assert!(auto_save_failure_blocks(1_000, 2_199));
        assert!(!auto_save_failure_blocks(1_000, 2_200));
    }

    #[test]
    fn auto_save_failure_time_set_is_strictly_over_60s() {
        assert_eq!(auto_save_failure_time_after_attempt(1_000, 1_060), None);
        assert_eq!(
            auto_save_failure_time_after_attempt(1_000, 1_061),
            Some(1_061)
        );
        assert_eq!(auto_save_failure_time_after_attempt(50, 10), None);
    }
}

#[cfg(test)]
#[path = "tests/write_coding_choice_test.rs"]
mod write_coding_choice_test;
