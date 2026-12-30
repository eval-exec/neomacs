//! File-name coding helpers (stage-4 K2 oracleb batch 4).
//!
//! GNU `decode_file_name` and the write-region coding-system resolution were
//! moved here verbatim from `system/fileio`: they read only evaluator
//! variables/buffer slots plus the lower encoding layer, so the evaluator
//! files that call them (file-notify's path-to-Lisp conversion and the
//! native fns write path) do not name the core system module.  The core
//! fileio module re-exports the names its remaining callers use.

use neovm_value::heap_types::LispString;
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::value::{Value, ValueKind};

/// RAII specpdl root scope for operations that call `ENCODE_FILE` or
/// `DECODE_FILE` (which can invoke arbitrary Lisp coding-system hooks and
/// trigger GC).
pub struct FileCodingRoots<'owner> {
    eval: &'owner mut crate::emacs_core::eval::Context,
    mark: crate::emacs_core::eval::SpecpdlRootScopeState,
}

impl<'owner> FileCodingRoots<'owner> {
    pub fn enter(eval: &'owner mut crate::emacs_core::eval::Context) -> Self {
        let mark = eval.save_specpdl_roots();
        Self { eval, mark }
    }

    pub fn context(&mut self) -> &mut crate::emacs_core::eval::Context {
        self.eval
    }

    pub fn root_value(&mut self, value: Value) {
        self.eval.push_specpdl_root(value);
    }

    pub fn root_slice(&mut self, values: &[Value]) {
        for value in values {
            self.eval.push_specpdl_root(*value);
        }
    }

    pub fn root_string_properties(&mut self, text: &LispString) {
        neovm_value::gc_trace::GcTrace::trace_roots_with(text, &mut |value| {
            self.eval.push_specpdl_root(value);
        });
    }
}

impl Drop for FileCodingRoots<'_> {
    fn drop(&mut self) {
        self.eval.restore_specpdl_roots(self.mark);
    }
}

/// GNU `DECODE_FILE`: the Lisp name for the file-name BYTES the system
/// returned. Runs Lisp when the coding system has conversion functions.
pub fn decode_file_name_lisp(
    eval: &mut crate::emacs_core::eval::Context,
    bytes: &[u8],
) -> Result<neovm_value::heap_types::LispString, neovm_value::error::Flow> {
    neovm_text::encoding::decode_file_name_in_context(eval, bytes)
}

/// GNU `ENCODE_FILE`: the bytes the system knows the Lisp name FILENAME by.
///
/// It applies `file-name-coding-system` and refuses a name with a NUL. It runs
/// Lisp when the coding system has conversion functions, so values the caller
/// still needs must be rooted.
pub fn encode_file_name_lisp(
    eval: &mut crate::emacs_core::eval::Context,
    filename: &neovm_value::heap_types::LispString,
) -> Result<neovm_value::heap_types::LispString, neovm_value::error::Flow> {
    let encoded = neovm_text::encoding::encode_file_name_in_context(
        eval,
        Value::heap_string(filename.clone()),
    )?;
    Ok(encoded
        .as_lisp_string()
        .expect("ENCODE_FILE returns a string")
        .clone())
}

/// An OS filesystem path ready to cross the platform syscall boundary.
///
/// There is intentionally no raw `&LispString -> PathBuf` conversion at the
/// boundary: callers must either encode a Lisp file name through GNU's
/// `ENCODE_FILE` (`file-name-coding-system`, via [`Self::encode`]), wrap bytes
/// that already came from `ENCODE_FILE` or the OS
/// ([`Self::from_encoded_bytes`]), or explicitly opt into one of GNU's
/// documented raw-`SSDATA` seams ([`Self::from_gnu_raw_ssdata`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EncodedOsPath(std::path::PathBuf);

impl EncodedOsPath {
    /// Encode a Lisp file name through GNU `ENCODE_FILE`
    /// (`file-name-coding-system`), refusing embedded NUL bytes.
    ///
    /// May run Lisp coding-system conversion hooks; callers must keep any live
    /// Lisp values rooted across this call.
    pub fn encode(
        eval: &mut crate::emacs_core::eval::Context,
        filename: &LispString,
    ) -> Result<Self, neovm_value::error::Flow> {
        encode_file_name_lisp(eval, filename)
            .map(|encoded| Self::from_encoded_bytes(encoded.as_bytes()))
    }

    /// Wrap bytes that already crossed GNU `ENCODE_FILE` or were returned by
    /// the operating system (for example directory entry names or pre-encoded
    /// temp-file candidates).
    #[must_use]
    pub fn from_encoded_bytes(bytes: &[u8]) -> Self {
        Self(neovm_edit::emacs_core::file_name::os_path_from_encoded_bytes(bytes))
    }

    /// Wrap a Lisp string's raw `SSDATA` bytes for GNU seams that deliberately
    /// bypass `ENCODE_FILE` (such as `module-load` at `src/emacs-module.c:1221`,
    /// `AF_LOCAL` socket addresses at `src/process.c:4114-4118, 2767`,
    /// `kill-emacs` auto-save unlink at `src/emacs.c:3036-3037`, and
    /// bootstrap-without-`Context` fallbacks).
    #[must_use]
    pub fn from_gnu_raw_ssdata(filename: &LispString) -> Self {
        Self(neovm_edit::emacs_core::file_name::os_path_from_encoded_bytes(filename.as_bytes()))
    }

    #[must_use]
    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }

    #[must_use]
    pub fn into_path_buf(self) -> std::path::PathBuf {
        self.0
    }

    /// Join raw OS entry bytes onto this encoded directory path.
    #[must_use]
    pub fn join_encoded_bytes(&self, entry_bytes: &[u8]) -> std::path::PathBuf {
        self.0
            .join(neovm_edit::emacs_core::file_name::os_path_from_encoded_bytes(entry_bytes))
    }
}

impl std::ops::Deref for EncodedOsPath {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for EncodedOsPath {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for EncodedOsPath {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl From<EncodedOsPath> for std::path::PathBuf {
    fn from(path: EncodedOsPath) -> Self {
        path.0
    }
}

/// [`encode_file_name_lisp`] as the typed OS path a system call takes.
pub fn encode_file_path(
    eval: &mut crate::emacs_core::eval::Context,
    filename: &neovm_value::heap_types::LispString,
) -> Result<EncodedOsPath, neovm_value::error::Flow> {
    EncodedOsPath::encode(eval, filename)
}

/// Typed fallback for operations that share GNU's write-coding precedence but
/// differ when neither a dynamic nor a buffer coding system is selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteCodingFallback {
    Utf8,
    RawText,
}

/// Resolve the coding system to use for writing as an interned protocol value.
///
/// Priority:
/// 1. `coding-system-for-write` (if bound and non-nil)
/// 2. the buffer's visible `buffer-file-coding-system`
/// 3. the caller's operation-specific fallback
pub(crate) fn resolve_write_coding_system(
    eval: &crate::emacs_core::eval::Context,
    buffer_id: neovm_edit::buffer::BufferId,
    fallback: WriteCodingFallback,
) -> neovm_text::encoding::RuntimeCodingSystem {
    neovm_text::encoding::RuntimeCodingSystem::from_symbol(resolve_write_coding_system_symbol(
        eval, buffer_id, fallback,
    ))
}

pub fn resolve_write_coding_system_symbol(
    eval: &crate::emacs_core::eval::Context,
    buffer_id: neovm_edit::buffer::BufferId,
    fallback: WriteCodingFallback,
) -> SymId {
    // 1. Check coding-system-for-write
    let coding_system_for_write = eval.visible_variable_value_or_nil("coding-system-for-write");
    if let Some(symbol) = coding_system_value_to_symbol(&coding_system_for_write) {
        return symbol;
    }

    // 2. Read the visible per-buffer slot, not only an explicitly local
    // override.  GNU's BVAR accessor sees the inherited slot value too.
    if let Some(buf) = eval.edit.buffers.get(buffer_id)
        && let Some(val) = buf.buffer_local_value("buffer-file-coding-system")
        && let Some(symbol) = coding_system_value_to_symbol(&val)
    {
        return symbol;
    }

    match fallback {
        WriteCodingFallback::Utf8 => intern("utf-8"),
        WriteCodingFallback::RawText => intern("raw-text"),
    }
}

/// Extract a coding system name from a `Value` (symbol or string).
/// Returns `None` for nil / unrecognized types.
pub fn coding_system_value_to_name(val: &Value) -> Option<String> {
    match val.kind() {
        ValueKind::Nil => None,
        ValueKind::Symbol(id) => {
            let name = resolve_sym(id).to_owned();
            if name == "nil" { None } else { Some(name) }
        }
        ValueKind::String => {
            // Coding-system names are ASCII protocol identifiers; decode lossily.
            let name = val
                .as_lisp_string()
                .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
                .unwrap_or_default();
            if name.is_empty() || name == "nil" {
                None
            } else {
                Some(name)
            }
        }
        _ => None,
    }
}

/// Preserve the actual coding symbol at runtime selection boundaries.
/// Legacy textual inputs are interned once; symbol inputs keep EQ identity.
pub fn coding_system_value_to_symbol(value: &Value) -> Option<SymId> {
    match value.kind() {
        ValueKind::Nil => None,
        ValueKind::Symbol(symbol) => Some(symbol),
        ValueKind::String => {
            let string = value.as_lisp_string()?;
            let name = neovm_value::emacs_char::to_utf8_lossy(string.as_bytes());
            if name.is_empty() || name == "nil" {
                None
            } else {
                Some(intern(&name))
            }
        }
        _ => None,
    }
}
