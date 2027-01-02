//! Image `:file` path resolution and GNU `ENCODE_FILE` encoding.
//!
//! GNU resolves an image spec's `:file` via `image_find_image_fd` (`src/image.c:4418`),
//! which runs `openp` (`src/lread.c:1756`) over a search path of
//! `[expand-file-name("images", data-directory), ...x-bitmap-file-path]`,
//! strips any leading `/:` quoted-file-name prefix, and encodes each candidate
//! through `ENCODE_FILE` (`file-name-coding-system`) before touching the OS.
//!
//! This module preserves Neomacs's zero-I/O and zero-NSS evaluator invariant by
//! performing lexical expansion and `ENCODE_FILE` encoding on the evaluator
//! thread (producing an [`EncodedImageFilePlan`]) while deferring filesystem
//! probing and `~` / `~user` (`getpwuid` / `getpwnam`) lookups to the
//! off-thread submission worker and header prober.

use neovm_edit::buffer::{Buffer, BufferId};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::file_coding::encode_file_name_lisp;
use neovm_eval::emacs_core::eval::data::file_name_expand::{
    expand_file_name, expand_file_name_bytes_with_home, expand_file_name_result_multibyte,
    expand_file_name_with_home, file_name_absolute_p, file_name_lisp_from_bytes,
};
use neovm_eval::emacs_core::eval::protocol::image_catalog::{
    DeferredHomeLookup, EncodedImageCandidate, EncodedImageFilePlan, EncodedImagePath,
    ImageDataSource, ImageFileName, ImagePathEnvironment, ImageResolveRequest, ImageResolveSource,
};
use neovm_eval::emacs_core::load::image_data_directory;
use neovm_text::encoding::FileNameCodecSnapshot;
use neovm_value::error::Flow;
#[cfg(not(unix))]
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::system_vocab::file_names::file_name_absolute_bytes_p;
use neovm_value::value::list_to_vec;
use std::path::Path;

/// Resolve an image `:file` the way GNU's `image_find_image_fd` does: try each
/// `search_path` element in order, forming `expand_file_name(file, dir)`, and
/// return the first candidate that is a readable, non-directory file.
///
/// A leading `/:` (the quoted-file-name prefix) is stripped, matching `openp`.
pub(crate) fn image_find_image_file(file: &str, search_path: &[String]) -> Option<String> {
    /// `openp`'s per-element step: strip the `/:` quote prefix, then probe the
    /// filesystem. Directories do not count (GNU treats them as `EISDIR`).
    fn probe(candidate: String) -> Option<String> {
        let probe = candidate
            .strip_prefix("/:")
            .map(|rest| rest.to_owned())
            .unwrap_or(candidate);
        Path::new(&probe).is_file().then_some(probe)
    }

    // openp: a nil/empty path means "use str as-is".
    if search_path.is_empty() {
        return probe(file.to_owned());
    }

    for dir in search_path {
        // expand_file_name ignores `dir` when `file` is already absolute.
        let candidate = expand_file_name(file, Some(dir));
        if let Some(found) = probe(candidate) {
            return Some(found);
        }
    }
    None
}

/// One image `:file`, classified by how it becomes a filesystem path.
///
/// Retained as the standalone/fallback classifier when no evaluator-captured
/// [`EncodedImageFilePlan`] is attached.
#[derive(Clone, Debug)]
pub enum ImageFileRequest {
    /// Open verbatim -- already absolute, or `~/`-expanded against a cached
    /// home. No resolution or I/O is required.
    Direct(String),
    /// A `~`-prefixed name that could not be expanded inline (either `~user`,
    /// which may consult NSS/LDAP, or `~/...` with no cached home). Resolved
    /// off-thread via lexical `expand-file-name`.
    ExpandHome(String),
    /// A relative name that must be searched against the image search path
    /// (GNU `image_find_image_fd`). Resolved off-thread by probing the
    /// filesystem, which must not happen on the evaluator thread.
    Search {
        name: String,
        search_path: Vec<String>,
    },
}

impl ImageFileRequest {
    /// Pure classification -- no I/O, no NSS. `home` is the cached `$HOME`
    /// (so `~/...` and `~` resolve inline); `search_path` is captured for the
    /// relative case.
    pub fn classify(file: &str, home: Option<&str>, search_path: Vec<String>) -> Self {
        // `~/...` and `~` expand against a cached home with no I/O.
        if let Some(home) = home
            && (file == "~" || file.starts_with("~/"))
        {
            return ImageFileRequest::Direct(expand_file_name_with_home(file, None, Some(home)));
        }
        // Any other `~`-prefix (`~user`, or `~/...` with no cached home) may
        // need NSS or $HOME lookup: defer to the worker.
        if file.starts_with('~') {
            return ImageFileRequest::ExpandHome(file.to_owned());
        }
        // Absolute: open verbatim.
        if file_name_absolute_p(file) {
            return ImageFileRequest::Direct(file.to_owned());
        }
        // Relative: GNU image_find_image_fd search, off-thread.
        ImageFileRequest::Search {
            name: file.to_owned(),
            search_path,
        }
    }

    /// Whether the evaluator thread must hand this to the submission worker
    /// (because resolution may touch the filesystem or NSS).
    pub fn needs_off_thread(&self) -> bool {
        !matches!(self, ImageFileRequest::Direct(_))
    }

    /// The stable string the image catalog dedups entries on: the expanded
    /// path for inline-resolved `Direct`, otherwise the raw name.
    pub fn cache_key(&self) -> &str {
        match self {
            ImageFileRequest::Direct(s) | ImageFileRequest::ExpandHome(s) => s,
            ImageFileRequest::Search { name, .. } => name,
        }
    }

    /// Produce the absolute filesystem path, or `None` if no search-path
    /// element matches. `Direct` is the identity; `ExpandHome` is a lexical
    /// `expand-file-name`; `Search` probes the filesystem.
    pub fn resolve(&self) -> Option<String> {
        match self {
            ImageFileRequest::Direct(s) => Some(s.clone()),
            ImageFileRequest::ExpandHome(s) => Some(expand_file_name(s, None)),
            ImageFileRequest::Search { name, search_path } => {
                image_find_image_file(name, search_path)
            }
        }
    }
}

/// Strip GNU's leading `/:` quoted-file-name prefix (`src/lread.c:1831-1834`),
/// preserving multibyte/unibyte string storage kind.
fn strip_quoted_prefix(candidate: &LispString) -> LispString {
    if candidate.schars() > 2 && candidate.as_bytes().starts_with(b"/:") {
        let rest = candidate.as_bytes()[2..].to_vec();
        file_name_lisp_from_bytes(rest, candidate.is_multibyte())
    } else {
        candidate.clone()
    }
}

/// Read `HOME` purely from in-memory environment variables without ever
/// consulting NSS (`getpwuid`/`getpwnam`).
///
/// When `process-environment` explicitly contains `HOME=value`, that exact
/// Lisp string is returned (preserving multibyte/unibyte mode). When
/// `process-environment` contains a bare `"HOME"` (explicitly unset) or has no
/// `HOME` entry and no Windows fallback env var, returns `None` so `~/...`
/// defers to the off-thread worker.
fn home_lisp_from_process_environment_no_nss(
    eval: &Context,
    buf: Option<&Buffer>,
) -> Option<LispString> {
    let vars = eval.variables();
    if let Some(env_list) = vars.value_in_buffer(buf, intern("process-environment"))
        && let Some(entries) = list_to_vec(&env_list)
    {
        for entry in entries {
            let Some(string) = entry.as_lisp_string() else {
                continue;
            };
            let bytes = string.as_bytes();
            let (key, val) = match bytes.iter().position(|&b| b == b'=') {
                Some(eq) => (&bytes[..eq], Some(&bytes[eq + 1..])),
                None => (bytes, None),
            };
            let key_matches = if cfg!(windows) {
                key.eq_ignore_ascii_case(b"HOME")
            } else {
                key == b"HOME"
            };
            if key_matches {
                // Bare "HOME" (no `=`) means unset in Lisp `process-environment`;
                // do NOT call `getpwuid` on the evaluator thread.
                return val
                    .map(|home| file_name_lisp_from_bytes(home.to_vec(), string.is_multibyte()));
            }
        }
        // `process-environment` is non-empty and omits `HOME`: honor Lisp's
        // environment without falling back to `getpwuid`.
        #[cfg(windows)]
        {
            let home = neovm_value::system_vocab::w32_env::resolve_windows_home();
            return Some(ForeignBytes::from_os_str(&home.path).into_string_by_content());
        }
        #[cfg(not(windows))]
        {
            return None;
        }
    }
    // `process-environment` is unset/nil (e.g. standalone unit harness): check
    // the process's in-memory env vars only (still zero NSS).
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::env::var_os("HOME").map(|val| LispString::from_unibyte(val.as_bytes().to_vec()))
    }
    #[cfg(windows)]
    {
        let home = neovm_value::system_vocab::w32_env::resolve_windows_home();
        Some(ForeignBytes::from_os_str(&home.path).into_string_by_content())
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::env::var_os("HOME").map(|val| ForeignBytes::from_os_str(&val).into_string_by_content())
    }
}

fn fallback_default_directory() -> LispString {
    if cfg!(windows) {
        LispString::from_utf8("C:/")
    } else {
        LispString::from_utf8("/")
    }
}

fn fallback_image_data_directory_lisp() -> LispString {
    let dir = image_data_directory();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        LispString::from_unibyte(dir.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        ForeignBytes::from_os_str(dir.as_os_str()).into_string_by_content()
    }
}

/// Purely lexical join of `dir` and a relative child `segment` (e.g. `"images"`),
/// preserving any leading `~user` prefix without invoking NSS.
fn join_relative_segment_lexical(dir: &LispString, segment: &[u8]) -> LispString {
    let mut bytes = dir.as_bytes().to_vec();
    if !bytes.is_empty() && !bytes.ends_with(b"/") && !(cfg!(windows) && bytes.ends_with(b"\\")) {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(segment);
    file_name_lisp_from_bytes(bytes, dir.is_multibyte())
}

/// Capture GNU `image_find_image_fd`'s dynamic search path, `HOME`,
/// `default-directory`, and active `file-name-coding-system` codec visible in
/// `buffer_id` (or the current buffer when `None`) as plain owned data.
///
/// Performs ZERO filesystem I/O, ZERO NSS (`getpwnam`/`getpwuid`), and ZERO
/// Lisp execution.
#[doc(hidden)]
pub fn capture_image_path_environment_for_buffer(
    eval: &Context,
    buffer_id: Option<BufferId>,
) -> ImagePathEnvironment {
    let vars = eval.variables();
    let buf = buffer_id
        .and_then(|id| eval.edit.buffers.get(id))
        .or_else(|| eval.edit.buffers.current_buffer());
    let home = home_lisp_from_process_environment_no_nss(eval, buf);
    let default_dir = vars
        .value_in_buffer(buf, intern("default-directory"))
        .and_then(|val| val.as_lisp_string().cloned())
        .unwrap_or_else(fallback_default_directory);

    let mut search_path = Vec::new();
    // GNU `src/image.c:4426-4428`:
    //   search_path = Fcons (Fexpand_file_name ("images", Vdata_directory),
    //                        Vx_bitmap_file_path);
    // Keep `~user` unexpanded here so capturing the environment never calls
    // `getpwnam` on the evaluator thread; expansion happens per-candidate below.
    let data_images = match vars
        .value_in_buffer(buf, intern("data-directory"))
        .and_then(|value| value.as_lisp_string().cloned())
    {
        Some(data_dir) => join_relative_segment_lexical(&data_dir, b"images"),
        None => fallback_image_data_directory_lisp(),
    };
    search_path.push(ImageFileName::from(&data_images));

    if let Some(bitmap_path) = vars.value_in_buffer(buf, intern("x-bitmap-file-path")) {
        let mut cursor = bitmap_path;
        while cursor.is_cons() {
            if let Some(dir) = cursor.cons_car().as_lisp_string() {
                search_path.push(ImageFileName::from(dir));
            }
            cursor = cursor.cons_cdr();
        }
    }

    let file_name_codec = FileNameCodecSnapshot::capture_for_buffer(eval, buffer_id);

    ImagePathEnvironment {
        home_directory: home.as_ref().map(ImageFileName::from),
        default_directory: ImageFileName::from(&default_dir),
        search_path,
        file_name_codec,
    }
}

/// Capture the current buffer's [`ImagePathEnvironment`].
#[doc(hidden)]
pub fn capture_image_path_environment(eval: &Context) -> ImagePathEnvironment {
    capture_image_path_environment_for_buffer(eval, None)
}

fn is_tilde_home_self(bytes: &[u8]) -> bool {
    bytes == b"~" || bytes.starts_with(b"~/") || (cfg!(windows) && bytes.starts_with(b"~\\"))
}

/// Whether `bytes` begins with a `~` prefix that would consult NSS (`~user`,
/// or `~` / `~/...` when no cached `HOME` is available).
fn needs_off_thread_home(bytes: &[u8], has_home: bool) -> bool {
    bytes.starts_with(b"~") && !(has_home && is_tilde_home_self(bytes))
}

fn split_tilde_prefix(file: &LispString) -> (LispString, Option<LispString>) {
    let bytes = file.as_bytes();
    let sep = bytes
        .iter()
        .position(|&b| b == b'/' || (cfg!(windows) && b == b'\\'));
    match sep {
        Some(idx) => {
            let prefix = file_name_lisp_from_bytes(bytes[..idx].to_vec(), file.is_multibyte());
            let tail = file_name_lisp_from_bytes(bytes[idx + 1..].to_vec(), file.is_multibyte());
            (prefix, Some(tail))
        }
        None => (file.clone(), None),
    }
}

/// Purely lexical `expand_file_name_bytes_with_home` that is guaranteed never
/// to call `getpwnam` / `getpwuid` because callers ensure neither `name` nor
/// `default_directory` starts with an unresolvable `~` prefix.
fn expand_without_nss(
    name: &LispString,
    default_directory: Option<&LispString>,
    home: Option<&LispString>,
) -> LispString {
    let default_dir = default_directory
        .cloned()
        .unwrap_or_else(fallback_default_directory);
    let bytes = expand_file_name_bytes_with_home(
        name.as_bytes(),
        Some(default_dir.as_bytes()),
        home.map(LispString::as_bytes),
        true,
    );
    let home_used = name.as_bytes().starts_with(b"~") && home.is_some();
    let home_unibyte_non_ascii =
        home_used && home.is_some_and(|h| !h.is_multibyte() && !h.is_ascii());
    let home_multibyte = home_used && home.is_some_and(LispString::is_multibyte);
    let mut multibyte = expand_file_name_result_multibyte(name, &default_dir) || home_multibyte;
    // Mirror GNU `Fexpand_file_name`: when unibyte `HOME` bytes are valid
    // UTF-8, `make_string` yields multibyte; when they contain raw non-UTF-8
    // bytes (e.g. a lone `0xE9`), keep the result unibyte rather than forming
    // malformed Emacs multibyte bytes.
    if home_unibyte_non_ascii && std::str::from_utf8(&bytes).is_err() {
        multibyte = false;
    }
    file_name_lisp_from_bytes(bytes, multibyte)
}

/// Purely lexical join of `dir` and a relative child `file`, preserving any
/// leading `~user` prefix without invoking NSS and choosing string mode via
/// GNU's `expand-file-name` rule so unibyte raw filename bytes stay raw.
fn join_relative_paths_lexical(dir: &LispString, file: &LispString) -> LispString {
    let mut bytes = dir.as_bytes().to_vec();
    if !bytes.is_empty() && !bytes.ends_with(b"/") && !(cfg!(windows) && bytes.ends_with(b"\\")) {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(file.as_bytes());
    let multibyte = expand_file_name_result_multibyte(file, dir);
    file_name_lisp_from_bytes(bytes, multibyte)
}

fn deferred_home_lookup(encoded_prefix: &EncodedImagePath) -> DeferredHomeLookup {
    if encoded_prefix.as_bytes() == b"~" {
        DeferredHomeLookup::CurrentAccount
    } else {
        DeferredHomeLookup::NamedUser(encoded_prefix.as_bytes().to_vec())
    }
}

/// Combine a relative `file` with a `~user` (or `~`-without-HOME) base directory
/// `dir` without ever consulting NSS, returning `(tilde_prefix, optional_tail)`.
fn combine_tilde_dir_and_relative(
    dir: &LispString,
    file: &LispString,
) -> (LispString, Option<LispString>) {
    let (prefix, dir_tail) = split_tilde_prefix(dir);
    let mut tail_bytes = match dir_tail {
        Some(tail) if !tail.as_bytes().is_empty() => {
            let mut buf = tail.as_bytes().to_vec();
            if !buf.ends_with(b"/") && !(cfg!(windows) && buf.ends_with(b"\\")) {
                buf.push(b'/');
            }
            buf
        }
        _ => Vec::new(),
    };
    tail_bytes.extend_from_slice(file.as_bytes());
    // Follow GNU `expand-file-name` string-mode rules so raw unibyte bytes in
    // `file` are never promoted to multibyte and re-encoded.
    let multibyte = expand_file_name_result_multibyte(file, dir);
    let tail = (!tail_bytes.is_empty()).then(|| file_name_lisp_from_bytes(tail_bytes, multibyte));
    (prefix, tail)
}

/// Encode a single `(dir, file)` search candidate without touching NSS or the
/// filesystem.
fn encode_search_candidate<E>(
    file: &LispString,
    dir: &LispString,
    default_dir: &LispString,
    home: Option<&LispString>,
    encode: &mut impl FnMut(&LispString) -> Result<EncodedImagePath, E>,
) -> Result<Option<EncodedImageCandidate>, E> {
    let has_home = home.is_some();

    // Case 1: `dir` itself starts with `~user` (or `~` without cached HOME).
    if needs_off_thread_home(dir.as_bytes(), has_home) {
        let (prefix_lisp, tail_lisp) = combine_tilde_dir_and_relative(dir, file);
        let encoded_prefix = encode(&prefix_lisp)?;
        let encoded_tail = match tail_lisp {
            Some(tail) if !tail.as_bytes().is_empty() => Some(encode(&tail)?),
            _ => None,
        };
        return Ok(Some(EncodedImageCandidate::ExpandHome {
            lookup: deferred_home_lookup(&encoded_prefix),
            encoded_tail,
        }));
    }

    // Case 2: `dir` is relative and `default_dir` starts with `~user` (or `~`
    // without cached HOME).
    let dir_is_absolute_or_self_tilde = file_name_absolute_bytes_p(dir.as_bytes())
        || (has_home && is_tilde_home_self(dir.as_bytes()));
    if !dir_is_absolute_or_self_tilde && needs_off_thread_home(default_dir.as_bytes(), has_home) {
        let joined_rel = join_relative_paths_lexical(dir, file);
        let (prefix_lisp, tail_lisp) = combine_tilde_dir_and_relative(default_dir, &joined_rel);
        let encoded_prefix = encode(&prefix_lisp)?;
        let encoded_tail = match tail_lisp {
            Some(tail) if !tail.as_bytes().is_empty() => Some(encode(&tail)?),
            _ => None,
        };
        return Ok(Some(EncodedImageCandidate::ExpandHome {
            lookup: deferred_home_lookup(&encoded_prefix),
            encoded_tail,
        }));
    }

    // Case 3: both `dir` and `default_dir` are NSS-free; expand purely lexically.
    let expanded_dir = expand_without_nss(dir, Some(default_dir), home);
    let expanded = expand_without_nss(file, Some(&expanded_dir), home);
    if !file_name_absolute_bytes_p(expanded.as_bytes()) {
        return Ok(None);
    }
    let candidate = strip_quoted_prefix(&expanded);
    Ok(Some(EncodedImageCandidate::Direct(encode(&candidate)?)))
}

/// Core planner shared by both the live `&mut Context` GNU `ENCODE_FILE` path
/// and the read-only layout snapshot path.
fn build_encoded_image_file_plan<E>(
    file: &LispString,
    env: &ImagePathEnvironment,
    mut encode: impl FnMut(&LispString) -> Result<EncodedImagePath, E>,
) -> Result<EncodedImageFilePlan, E> {
    let home = env
        .home_directory
        .as_ref()
        .map(ImageFileName::to_lisp_string);
    let has_home = home.is_some();
    let default_dir = env.default_directory.to_lisp_string();
    let bytes = file.as_bytes();

    // `~` and `~/...` expand inline when HOME is known, with zero I/O or NSS.
    if has_home && is_tilde_home_self(bytes) {
        let expanded = expand_without_nss(file, None, home.as_ref());
        let candidate = strip_quoted_prefix(&expanded);
        return Ok(EncodedImageFilePlan::Direct(encode(&candidate)?));
    }

    // `~user` (or `~/...` with no cached HOME): defer NSS home lookup off-thread,
    // but run ENCODE_FILE on the prefix (validating NUL) and tail now.
    if bytes.starts_with(b"~") {
        let (prefix_lisp, tail_lisp) = split_tilde_prefix(file);
        let encoded_prefix = encode(&prefix_lisp)?;
        let encoded_tail = match tail_lisp {
            Some(tail) if !tail.as_bytes().is_empty() => Some(encode(&tail)?),
            _ => None,
        };
        return Ok(EncodedImageFilePlan::ExpandHome {
            lookup: deferred_home_lookup(&encoded_prefix),
            encoded_tail,
        });
    }

    // Absolute `:file` (including `/:...`): clean lexically, strip leading `/:`,
    // and run ENCODE_FILE.
    if file_name_absolute_bytes_p(bytes) {
        let expanded = expand_without_nss(file, None, home.as_ref());
        let candidate = strip_quoted_prefix(&expanded);
        return Ok(EncodedImageFilePlan::Direct(encode(&candidate)?));
    }

    // Relative `:file`: expand against every element in
    // `[data-directory/images, ...x-bitmap-file-path]` and ENCODE_FILE each
    // candidate. Off-thread worker probes the resulting OS paths in order.
    if env.search_path.is_empty() {
        let mut candidates = Vec::new();
        if let Some(cand) =
            encode_search_candidate(file, &default_dir, &default_dir, home.as_ref(), &mut encode)?
        {
            candidates.push(cand);
        }
        return Ok(EncodedImageFilePlan::SearchCandidates(candidates));
    }

    let mut candidates = Vec::with_capacity(env.search_path.len());
    for dir_name in &env.search_path {
        let dir = dir_name.to_lisp_string();
        if let Some(cand) =
            encode_search_candidate(file, &dir, &default_dir, home.as_ref(), &mut encode)?
        {
            candidates.push(cand);
        }
    }
    Ok(EncodedImageFilePlan::SearchCandidates(candidates))
}

/// Build an [`EncodedImageFilePlan`] on the evaluator thread by running full
/// GNU `ENCODE_FILE` (`file-name-coding-system`, including conversion hooks
/// and NUL rejection signaling `(wrong-type-argument filenamep ...)`).
#[doc(hidden)]
pub fn encode_image_file_plan_in_context(
    eval: &mut Context,
    file: &LispString,
) -> Result<EncodedImageFilePlan, Flow> {
    let env = capture_image_path_environment(eval);
    build_encoded_image_file_plan(file, &env, |candidate| {
        let encoded = encode_file_name_lisp(eval, candidate)?;
        Ok(EncodedImagePath::from_encoded_lisp_string(&encoded))
    })
}

/// Encode an SVG `:base-uri` through GNU `ENCODE_FILE` (`src/image.c:12012, 12031`).
#[doc(hidden)]
pub fn encode_image_base_uri_in_context(
    eval: &mut Context,
    base_uri: &LispString,
) -> Result<EncodedImagePath, Flow> {
    let encoded = encode_file_name_lisp(eval, base_uri)?;
    Ok(EncodedImagePath::from_encoded_lisp_string(&encoded))
}

/// Populate `request.file_plan` / `request.encoded_base_uri` via GNU `ENCODE_FILE`
/// on the evaluator thread.
#[doc(hidden)]
pub fn populate_encoded_image_paths_in_context(
    eval: &mut Context,
    request: &mut ImageResolveRequest,
) -> Result<(), Flow> {
    match &request.source {
        ImageResolveSource::File(file) => {
            let lisp_file = file.to_lisp_string();
            request.file_plan = Some(encode_image_file_plan_in_context(eval, &lisp_file)?);
        }
        ImageResolveSource::Data(ImageDataSource::WithBaseUri { base_uri, .. }) => {
            let lisp_uri = base_uri.to_lisp_string();
            request.encoded_base_uri = Some(encode_image_base_uri_in_context(eval, &lisp_uri)?);
        }
        ImageResolveSource::Data(ImageDataSource::Isolated(_)) => {}
    }
    Ok(())
}

/// Build an [`EncodedImageFilePlan`] from a synced [`ImagePathEnvironment`]
/// without running Lisp (used by `AsyncImageCatalog` during read-only layout walks).
#[doc(hidden)]
pub fn encode_image_file_plan_with_env(
    file: &LispString,
    env: &ImagePathEnvironment,
) -> Option<EncodedImageFilePlan> {
    build_encoded_image_file_plan(file, env, |candidate| {
        env.file_name_codec
            .encode_file_name(candidate)
            .map(EncodedImagePath::from_encoded_bytes)
            .ok_or(())
    })
    .ok()
}

/// Encode `:base-uri` from a synced [`ImagePathEnvironment`] without running Lisp.
#[doc(hidden)]
pub fn encode_image_base_uri_with_env(
    base_uri: &LispString,
    env: &ImagePathEnvironment,
) -> Option<EncodedImagePath> {
    env.file_name_codec
        .encode_file_name(base_uri)
        .map(EncodedImagePath::from_encoded_bytes)
}

#[cfg(test)]
#[path = "tests/image_path_test.rs"]
mod tests;
