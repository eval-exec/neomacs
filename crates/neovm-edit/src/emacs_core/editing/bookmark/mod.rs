//! Bookmark system -- persistent named positions.
//!
//! Provides Emacs-compatible bookmark functionality:
//! - `bookmark-set` -- create or update a bookmark at the current position
//! - `bookmark-jump` -- retrieve bookmark data (position, buffer, context)
//! - `bookmark-delete` -- remove a bookmark
//! - `bookmark-rename` -- rename a bookmark
//! - `bookmark-all-names` -- list all bookmark names
//! - `bookmark-get-filename` -- get the filename for a bookmark
//! - `bookmark-get-position` -- get the position for a bookmark
//! - `bookmark-get-annotation` -- get the annotation for a bookmark
//! - `bookmark-set-annotation` -- set the annotation for a bookmark
//! - `bookmark-save` -- serialize bookmarks to a string
//! - `bookmark-load` -- deserialize bookmarks from a string

use neovm_value::error::LispCondition;
#[cfg(any(test, feature = "test-support"))]
use neovm_value::error::expect_args;
use neovm_value::error::expect_min_args;
use std::collections::HashMap;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::buffer::LispCharPos1;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::gc_trace::GcTrace;
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind};
#[cfg(any(test, feature = "test-support"))]
use strum::{EnumString, IntoStaticStr};

// ---------------------------------------------------------------------------
// Bookmark types
// ---------------------------------------------------------------------------

/// A single bookmark entry.
#[derive(Clone, Debug)]
pub struct Bookmark {
    /// The bookmark name (human-readable label).
    pub name: LispString,
    /// The filename of the file the bookmark points to (if any).
    pub filename: Option<LispString>,
    /// The character position in the buffer/file.
    pub position: LispCharPos1,
    /// Text after the bookmark position, used for relocating if the file
    /// has changed.
    pub front_context: Option<LispString>,
    /// Text before the bookmark position, used for relocating.
    pub rear_context: Option<LispString>,
    /// An optional annotation (user note).
    pub annotation: Option<LispString>,
    /// A handler function name for jump (nil means default handler).
    pub handler: Option<LispString>,
}

// ---------------------------------------------------------------------------
// BookmarkManager
// ---------------------------------------------------------------------------

/// Central registry for all bookmarks.
#[derive(Clone, Debug)]
pub struct BookmarkManager {
    bookmarks: HashMap<BookmarkKey, Bookmark>,
    /// Most recently used bookmark names (most recent first).
    recent: Vec<LispString>,
    /// True if bookmarks have been modified since last save.
    modified: bool,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum BookmarkRecordKey {
    Filename,
    Position,
    Annotation,
}

#[cfg(any(test, feature = "test-support"))]
impl BookmarkRecordKey {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn from_lisp_value(value: &Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn name(self) -> &'static str {
        self.into()
    }
}

#[cfg(any(test, feature = "test-support"))]
fn bookmark_record_prop(record: &Value, key: BookmarkRecordKey) -> Option<Option<Value>> {
    let items = neovm_value::value::list_to_vec(record)?;
    for item in items {
        if item.is_cons() && BookmarkRecordKey::from_lisp_value(&item.cons_car()) == Some(key) {
            return Some(Some(item.cons_cdr()));
        }
    }
    Some(None)
}

impl Default for BookmarkManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BookmarkManager {
    /// Create a new empty bookmark manager.
    pub fn new() -> Self {
        Self {
            bookmarks: HashMap::new(),
            recent: Vec::new(),
            modified: false,
        }
    }

    /// Set (create or update) a bookmark.  Pushes the name to the front
    /// of the recently-used list.
    pub fn set(&mut self, name: LispString, mut bookmark: Bookmark) {
        bookmark.name = name.clone();
        self.bookmarks.insert(bookmark_lookup_key(&name), bookmark);
        self.touch_recent(name);
        self.modified = true;
    }

    /// Get a bookmark by name.
    pub fn get(&self, name: &LispString) -> Option<&Bookmark> {
        self.bookmarks.get(&bookmark_lookup_key(name))
    }

    /// Delete a bookmark. Returns true if it existed.
    pub fn delete(&mut self, name: &LispString) -> bool {
        let removed = self.bookmarks.remove(&bookmark_lookup_key(name)).is_some();
        if removed {
            self.recent.retain(|n| n != name);
            self.modified = true;
        }
        removed
    }

    /// Rename a bookmark.  Returns true on success, false if the old name
    /// does not exist or the new name is already taken.
    pub fn rename(&mut self, old: &LispString, new_name: LispString) -> bool {
        let old_key = bookmark_lookup_key(old);
        let new_key = bookmark_lookup_key(&new_name);
        if !self.bookmarks.contains_key(&old_key) {
            return false;
        }
        if old_key != new_key && self.bookmarks.contains_key(&new_key) {
            return false;
        }
        if let Some(mut bm) = self.bookmarks.remove(&old_key) {
            bm.name = new_name.clone();
            self.bookmarks.insert(new_key, bm);
            // Update recent list
            for entry in &mut self.recent {
                if entry == old {
                    *entry = new_name.clone();
                }
            }
            self.modified = true;
            true
        } else {
            false
        }
    }

    /// Return a sorted list of all bookmark names.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn all_names(&self) -> Vec<LispString> {
        let mut names: Vec<LispString> =
            self.bookmarks.values().map(|bm| bm.name.clone()).collect();
        names.sort_by_key(bookmark_string_to_runtime);
        names
    }

    #[cfg(feature = "test-support")]
    /// Return the most recently used bookmark names (most recent first).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recent_names(&self) -> &[LispString] {
        &self.recent
    }

    /// Whether the bookmark set has been modified since last save.
    pub fn is_modified(&self) -> bool {
        self.modified
    }

    /// Mark bookmarks as saved (clear modified flag).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn mark_saved(&mut self) {
        self.modified = false;
    }

    /// Serialize all bookmarks to a string.
    ///
    /// Format: one bookmark per block, separated by form-feeds.
    /// Each block:
    /// ```text
    /// NAME\nFILENAME\nPOSITION\nFRONT_CONTEXT\nREAR_CONTEXT\nANNOTATION\nHANDLER
    /// ```
    /// Empty optional fields are represented as the empty string.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn save_to_string(&self) -> String {
        let mut out = String::new();
        let mut bookmarks: Vec<&Bookmark> = self.bookmarks.values().collect();
        bookmarks.sort_by_key(|bm| bookmark_string_to_runtime(&bm.name));
        for (i, bm) in bookmarks.iter().enumerate() {
            if i > 0 {
                out.push('\x0C'); // form feed separator
            }
            out.push_str(&bookmark_string_to_runtime(&bm.name));
            out.push('\n');
            out.push_str(&optional_bookmark_string_to_runtime(bm.filename.as_ref()));
            out.push('\n');
            out.push_str(&bm.position.as_i64().to_string());
            out.push('\n');
            out.push_str(&optional_bookmark_string_to_runtime(
                bm.front_context.as_ref(),
            ));
            out.push('\n');
            out.push_str(&optional_bookmark_string_to_runtime(
                bm.rear_context.as_ref(),
            ));
            out.push('\n');
            out.push_str(&optional_bookmark_string_to_runtime(bm.annotation.as_ref()));
            out.push('\n');
            out.push_str(&optional_bookmark_string_to_runtime(bm.handler.as_ref()));
        }
        out
    }

    /// Deserialize bookmarks from a string produced by `save_to_string`.
    /// Replaces all current bookmarks.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn load_from_string(&mut self, data: &str) {
        self.bookmarks.clear();
        self.recent.clear();
        self.modified = false;

        if data.is_empty() {
            return;
        }

        for block in data.split('\x0C') {
            let lines: Vec<&str> = block.split('\n').collect();
            if lines.len() < 7 {
                continue; // malformed block, skip
            }
            let name = runtime_string_to_bookmark_string(lines[0]);
            if name.is_empty() {
                continue;
            }
            let filename =
                (!lines[1].is_empty()).then(|| runtime_string_to_bookmark_string(lines[1]));
            let position = LispCharPos1::new(lines[2].parse::<i64>().unwrap_or(1).max(1));
            let front_context =
                (!lines[3].is_empty()).then(|| runtime_string_to_bookmark_string(lines[3]));
            let rear_context =
                (!lines[4].is_empty()).then(|| runtime_string_to_bookmark_string(lines[4]));
            let annotation =
                (!lines[5].is_empty()).then(|| runtime_string_to_bookmark_string(lines[5]));
            let handler =
                (!lines[6].is_empty()).then(|| runtime_string_to_bookmark_string(lines[6]));
            let bm = Bookmark {
                name: name.clone(),
                filename,
                position,
                front_context,
                rear_context,
                annotation,
                handler,
            };
            self.bookmarks.insert(bookmark_lookup_key(&name), bm);
        }
    }

    /// Move `name` to the front of the recently-used list, removing
    /// duplicates.
    fn touch_recent(&mut self, name: LispString) {
        self.recent.retain(|n| n != &name);
        self.recent.insert(0, name);
    }

    // pdump accessors
    // Bookmark keys retain exact Lisp-string equality and are stable under the
    // non-moving GC despite their interior-mutability marker.
    #[allow(clippy::mutable_key_type)]
    #[doc(hidden)]
    pub fn dump_bookmarks(&self) -> &HashMap<BookmarkKey, Bookmark> {
        &self.bookmarks
    }
    #[doc(hidden)]
    pub fn dump_recent(&self) -> &[LispString] {
        &self.recent
    }
    #[allow(clippy::mutable_key_type)] // restores the exact Lisp bookmark-key representation
    #[doc(hidden)]
    pub fn from_dump(bookmarks: HashMap<BookmarkKey, Bookmark>, recent: Vec<LispString>) -> Self {
        Self {
            bookmarks,
            recent,
            modified: false,
        }
    }
}

impl GcTrace for BookmarkManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |value| roots.push(value));
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        let Self {
            bookmarks,
            recent,
            modified: _,
        } = self;
        // BookmarkKey is a property-free identity. The independently retained
        // record and recent strings preserve GNU's supplied text properties.
        for bookmark in bookmarks.values() {
            let Bookmark {
                name,
                filename,
                position: _,
                front_context,
                rear_context,
                annotation,
                handler,
            } = bookmark;
            name.trace_roots_with(visit);
            if let Some(filename) = filename {
                filename.trace_roots_with(visit);
            }
            if let Some(front_context) = front_context {
                front_context.trace_roots_with(visit);
            }
            if let Some(rear_context) = rear_context {
                rear_context.trace_roots_with(visit);
            }
            if let Some(annotation) = annotation {
                annotation.trace_roots_with(visit);
            }
            if let Some(handler) = handler {
                handler.trace_roots_with(visit);
            }
        }
        for name in recent {
            name.trace_roots_with(visit);
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn runtime_string_to_bookmark_string(text: &str) -> LispString {
    neovm_value::strings_core::plain_str_to_lisp_string(text, true)
}

/// Property-free, byte-faithful bookmark lookup identity.
///
/// GNU's bookmark-get-bookmark uses assoc-string, independent of properties.
/// Keep the semantic record and recent names separately: bookmark-set-name
/// preserves their properties. Only this derived identity has no GC edges.
/// The private field and shared accessor keep its constructor invariant intact.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
#[doc(hidden)]
pub struct BookmarkKey(LispString);

impl BookmarkKey {
    #[doc(hidden)]
    pub fn from_lisp_string(text: &LispString) -> Self {
        // Issue #131: build the map key from the exact Emacs bytes, normalized
        // to canonical multibyte (matching the previous always-multibyte key),
        // instead of round-tripping through a lossy/storage Rust string. This
        // keeps the bookmark key byte-faithful so distinct names (incl. real PUA
        // glyphs and eight-bit raw bytes) never collide.
        let normalized = if text.is_multibyte() {
            text.without_properties()
        } else {
            LispString::from_emacs_bytes(neovm_value::emacs_char::str_to_multibyte(text.as_bytes()))
        };
        Self(normalized)
    }

    #[doc(hidden)]
    pub fn as_lisp_string(&self) -> &LispString {
        &self.0
    }
}

fn bookmark_lookup_key(text: &LispString) -> BookmarkKey {
    BookmarkKey::from_lisp_string(text)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn bookmark_string_to_runtime(text: &LispString) -> String {
    // Issue #131: remaining consumers are display / print-buffer / sort text
    // reached through `&str`; a lossy UTF-8 rendering keeps real Unicode (incl.
    // PUA) while dropping the buggy storage-string sentinels.
    neovm_value::emacs_char::to_utf8_lossy(text.as_bytes())
}

fn optional_bookmark_string_to_runtime(text: Option<&LispString>) -> String {
    text.map(bookmark_string_to_runtime).unwrap_or_default()
}

// ===========================================================================
// Builtin helpers
// ===========================================================================

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_lisp_string(value: &Value) -> Result<LispString, Flow> {
    match value.kind() {
        ValueKind::String => Ok(value
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

#[allow(dead_code)]
fn expect_int(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

// ===========================================================================
// Builtins (evaluator-dependent)
// ===========================================================================

/// (bookmark-set NAME &optional NO-OVERWRITE) -> nil
///
/// In batch/non-file buffers GNU Emacs signals:
///   (error "Buffer not visiting a file or directory")
/// This implementation mirrors that behavior.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_set<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("bookmark-set", &args, 1)?;
    if args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-set"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let name = expect_lisp_string(&args[0])?;
    let _no_overwrite = args.get(1);

    let (position, filename) = {
        let (edit, _vars) = host.edit_and_vars();
        match edit.buffers.current_buffer() {
            Some(buffer) => (
                buffer.point_lisp_char_pos(),
                buffer.file_name_lisp_string().cloned(),
            ),
            None => (LispCharPos1::new(1), None),
        }
    };

    let filename = match filename {
        Some(path) => Some(path),
        None => {
            return Err(signal(
                "error",
                vec![Value::string("Buffer not visiting a file or directory")],
            ));
        }
    };

    let bm = Bookmark {
        name: name.clone(),
        filename,
        position,
        front_context: None,
        rear_context: None,
        annotation: None,
        handler: None,
    };
    host.bookmarks().set(name, bm);
    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (bookmark-jump NAME) -> alist with bookmark data
///
/// Returns an alist: ((filename . F) (position . P) (annotation . A))
/// or signals an error if the bookmark does not exist.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_bookmark_jump<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    if args.is_empty() || args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-jump"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let name = match args[0].kind() {
        ValueKind::Nil => {
            return Err(signal(
                "error",
                vec![Value::string("No bookmark specified")],
            ));
        }
        ValueKind::String => args[0]
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone(),
        _ => return Ok(Value::NIL),
    };

    match host.bookmarks().get(&name) {
        Some(bm) => {
            let filename_val = match &bm.filename {
                Some(f) => Value::heap_string(f.clone()),
                None => Value::NIL,
            };
            let position_val = Value::fixnum(bm.position.as_i64());
            let annotation_val = match &bm.annotation {
                Some(a) => Value::heap_string(a.clone()),
                None => Value::NIL,
            };
            let alist = Value::list(vec![
                Value::cons(Value::symbol("filename"), filename_val),
                Value::cons(Value::symbol("position"), position_val),
                Value::cons(Value::symbol("annotation"), annotation_val),
            ]);
            Ok(alist)
        }
        None => Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid bookmark {}",
                bookmark_string_to_runtime(&name)
            ))],
        )),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (bookmark-delete NAME &optional BATCH) -> nil
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_bookmark_delete<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    if args.is_empty() || args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-delete"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    // GNU Emacs accepts non-string NAME payloads and simply returns nil.
    // Only string names are actionable for deletion.
    if args[0].is_string() {
        let name = args[0]
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone();
        let _ = host.bookmarks().delete(&name);
    }
    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (bookmark-rename OLD NEW) -> nil
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_bookmark_rename<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    if args.is_empty() || args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-rename"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    // Batch-mode prompt fallbacks in GNU Emacs become end-of-file.
    if args.len() == 1 || args.get(1).is_some_and(|v| v.is_nil()) {
        return Err(signal(
            LispCondition::EndOfFile,
            vec![Value::string("Error reading from stdin")],
        ));
    }

    let old = &args[0];
    let new_name = &args[1];

    if old.is_string() {
        let old_name = old
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone();
        if host.bookmarks().get(&old_name).is_none() {
            return Err(signal(
                "error",
                vec![Value::string(format!(
                    "Invalid bookmark {}",
                    bookmark_string_to_runtime(&old_name)
                ))],
            ));
        }

        let target = match new_name.kind() {
            ValueKind::String => new_name
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload")
                .clone(),
            _ => {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid bookmark {}",
                        bookmark_string_to_runtime(&old_name)
                    ))],
                ));
            }
        };

        if host.bookmarks().rename(&old_name, target) {
            return Ok(Value::NIL);
        }
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid bookmark {}",
                bookmark_string_to_runtime(&old_name)
            ))],
        ));
    }

    if old.is_cons() {
        if new_name.is_string() {
            let name = new_name
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload");
            return Err(signal(
                "error",
                vec![Value::string(format!(
                    "Invalid bookmark {}",
                    bookmark_string_to_runtime(name)
                ))],
            ));
        }
        return Ok(Value::NIL);
    }

    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("consp"), Value::NIL],
    ))
}

/// (bookmark-all-names) -> list of bookmark names (sorted)
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_all_names<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("bookmark-all-names", &args, 0)?;
    let names: Vec<Value> = host
        .bookmarks()
        .all_names()
        .into_iter()
        .map(Value::heap_string)
        .collect();
    Ok(Value::list(names))
}

/// (bookmark-get-filename BOOKMARK) -> filename string or nil
///
/// BOOKMARK may be a bookmark name or a bookmark record alist.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_get_filename<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("bookmark-get-filename", &args, 1)?;

    if let Some(value) = bookmark_record_prop(&args[0], BookmarkRecordKey::Filename) {
        return Ok(value.unwrap_or(Value::NIL));
    }

    let name = expect_lisp_string(&args[0])?;
    let filename = host
        .bookmarks()
        .get(&name)
        .and_then(|bm| bm.filename.as_ref())
        .map(|s| Value::heap_string(s.clone()))
        .unwrap_or(Value::NIL);
    Ok(filename)
}

/// (bookmark-get-position BOOKMARK) -> integer position or nil
///
/// BOOKMARK may be a bookmark name or a bookmark record alist.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_get_position<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("bookmark-get-position", &args, 1)?;

    if let Some(value) = bookmark_record_prop(&args[0], BookmarkRecordKey::Position) {
        return Ok(value.unwrap_or(Value::NIL));
    }

    let name = expect_lisp_string(&args[0])?;
    let position = host
        .bookmarks()
        .get(&name)
        .map(|bm| Value::fixnum(bm.position.as_i64()))
        .unwrap_or(Value::NIL);
    Ok(position)
}

/// (bookmark-get-annotation BOOKMARK) -> annotation string or nil
///
/// BOOKMARK may be a bookmark name or a bookmark record alist.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_get_annotation<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("bookmark-get-annotation", &args, 1)?;

    if let Some(value) = bookmark_record_prop(&args[0], BookmarkRecordKey::Annotation) {
        return Ok(value.unwrap_or(Value::NIL));
    }

    let name = expect_lisp_string(&args[0])?;
    let annotation = host
        .bookmarks()
        .get(&name)
        .and_then(|bm| bm.annotation.as_ref())
        .map(|s| Value::heap_string(s.clone()))
        .unwrap_or(Value::NIL);
    Ok(annotation)
}

/// (bookmark-set-annotation BOOKMARK ANNOTATION) -> annotation string or nil
///
/// BOOKMARK is a bookmark name.  If missing, returns nil.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_bookmark_set_annotation<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("bookmark-set-annotation", &args, 2)?;
    let name = expect_lisp_string(&args[0])?;
    let annotation = if args[1].is_nil() {
        None
    } else {
        Some(expect_lisp_string(&args[1])?)
    };

    if let Some(mut bm) = host.bookmarks().get(&name).cloned() {
        bm.annotation = annotation.clone();
        host.bookmarks().set(name, bm);
        if let Some(value) = annotation {
            Ok(Value::heap_string(value))
        } else {
            Ok(Value::NIL)
        }
    } else {
        Ok(Value::NIL)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn default_bookmark_file() -> LispString {
    if let Ok(home) = std::env::var("HOME") {
        return LispString::from_utf8(&format!("{home}/.config/emacs/bookmarks"));
    }
    LispString::from_utf8(".config/emacs/bookmarks")
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn active_bookmark_default_file<H: crate::emacs_core::edit_host::EditHost>(host: &H) -> LispString {
    if let Some(v) =
        host.forwarded_variable_value(neovm_value::intern::intern("bookmark-default-file"))
        && let Some(ls) = v.as_lisp_string()
    {
        return ls.clone();
    }
    default_bookmark_file()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn bookmark_timestamp_file<H: crate::emacs_core::edit_host::EditHost>(
    host: &H,
) -> Option<LispString> {
    let value =
        host.forwarded_variable_value(neovm_value::intern::intern("bookmark-bookmarks-timestamp"))?;
    if !value.is_cons() {
        return None;
    };
    let pair_car = value.cons_car();
    pair_car.as_lisp_string().cloned()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn bookmark_save_stamp(path: &LispString) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Value::list(vec![
        Value::heap_string(path.clone()),
        Value::fixnum(now.as_secs() as i64),
        Value::fixnum(0),
        Value::fixnum(now.subsec_micros() as i64),
        Value::fixnum(0),
    ])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn set_bookmark_timestamp<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    file: &LispString,
) {
    host.store_variable_by_name("bookmark-bookmarks-timestamp", bookmark_save_stamp(file));
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (bookmark-save &optional PARG FILE BATCH) -> nil or save-stamp list
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[expect(
    clippy::disallowed_methods,
    reason = "Elisp bookmark-save. GNU write-region truncates the user's bookmark file; this is that primitive, not the publication seam."
)]
pub(crate) fn builtin_bookmark_save<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    if args.len() > 3 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-save"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let parg = args.first().cloned().unwrap_or(Value::NIL);
    let file_arg = args.get(1).cloned().unwrap_or(Value::NIL);
    let batch = args.get(2).cloned().unwrap_or(Value::NIL);

    if !file_arg.is_nil() && !file_arg.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), file_arg],
        ));
    }

    let make_default = !batch.is_nil();

    // Mirror bookmark-maybe-load-default-file: if we have never tracked a
    // bookmark file in this session, and there are no in-memory bookmarks,
    // eagerly load the default file if it exists.
    let configured_default = active_bookmark_default_file(host);
    if bookmark_timestamp_file(host).is_none()
        && host.bookmarks().all_names().is_empty()
        && super::file_name::lisp_file_name_to_path_buf(&configured_default).is_file()
    {
        let _ = builtin_bookmark_load(
            host,
            vec![
                Value::heap_string(configured_default.clone()),
                Value::T,
                Value::T,
            ],
        )?;
    }

    let path = if file_arg.is_string() {
        file_arg
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone()
    } else {
        if !parg.is_nil() {
            return Err(signal(
                LispCondition::EndOfFile,
                vec![Value::string("Error reading from stdin")],
            ));
        }
        bookmark_timestamp_file(host).unwrap_or(configured_default)
    };

    let data = host.bookmarks().save_to_string();
    let os_path = super::file_name::lisp_file_name_to_path_buf(&path);
    if let Some(parent) = os_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&os_path, data);
    host.bookmarks().mark_saved();

    if make_default {
        set_bookmark_timestamp(host, &path);
        return Ok(bookmark_save_stamp(&path));
    }

    if bookmark_timestamp_file(host).is_some_and(|default| default.as_bytes() == path.as_bytes()) {
        set_bookmark_timestamp(host, &path);
        return Ok(bookmark_save_stamp(&path));
    }

    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (bookmark-load FILE &optional OVERWRITE NO-MSG BATCH) -> message string or nil
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_bookmark_load<H: crate::emacs_core::edit_host::EditHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    if args.is_empty() || args.len() > 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("bookmark-load"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let file = match args[0].kind() {
        ValueKind::String => args[0]
            .as_lisp_string()
            .expect("ValueKind::String must carry LispString payload")
            .clone(),
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            ));
        }
    };
    let file_display = neovm_value::emacs_char::to_utf8_lossy(file.as_bytes());

    let data = match fs::read_to_string(super::file_name::lisp_file_name_to_path_buf(&file)) {
        Ok(data) => data,
        Err(_) => {
            return Err(signal(
                LispCondition::UserError,
                vec![Value::string(format!(
                    "Cannot read bookmark file {file_display}"
                ))],
            ));
        }
    };

    host.bookmarks().load_from_string(&data);

    let current_default =
        bookmark_timestamp_file(host).unwrap_or_else(|| active_bookmark_default_file(host));
    let set_default =
        args.get(3).is_some_and(|v| !v.is_nil()) || file.as_bytes() == current_default.as_bytes();
    if set_default {
        set_bookmark_timestamp(host, &file);
    }

    let no_msg = args.get(2).is_some_and(|v| !v.is_nil());
    if no_msg {
        return Ok(Value::NIL);
    }
    Ok(Value::string(format!(
        "Loading bookmarks from {file_display}...done"
    )))
}

// ===========================================================================
// Tests
// ===========================================================================
