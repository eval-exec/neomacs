use super::*;
use libloading::Library;
#[doc(hidden)]
pub use neovm_value::error::{
    FlowKind, FlowResultExt, expect_args, expect_args_range, expect_fixnum, signal_with_data,
};
use strum::{EnumString, IntoStaticStr};
use tree_sitter::{
    LANGUAGE_VERSION, Language, MIN_COMPATIBLE_LANGUAGE_VERSION, Parser, Point, Range as TSRange,
};
use tree_sitter_language::LanguageFn;

use neovm_edit::buffer::{Buffer, BufferId, EmacsBytePos, EmacsByteRange, LispCharPos1};
use neovm_edit::emacs_core::buffer::expect_buffer_id;
use neovm_text::emacs_core::treesit::{
    self as runtime, NODE_SLOT_PARSER, PARSER_SLOT_EMBED_LEVEL, PARSER_SLOT_LANGUAGE,
    PARSER_SLOT_NOTIFIERS, PARSER_SLOT_TAG, ParserFreshness, ParserInputRevision,
    ParserReparseKind, ParserTagFilter, QUERY_SLOT_LANGUAGE, QUERY_SLOT_SOURCE,
};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{NIL_SYM_ID, SymId, intern, resolve_sym};
use neovm_value::tagged::value::SymbolMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum TreesitNodeProperty {
    Named,
    Missing,
    Extra,
    Outdated,
    HasError,
    Live,
}

impl TreesitNodeProperty {
    #[doc(hidden)]
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum TreesitBuiltinPredicate {
    Named,
    Anonymous,
}

impl TreesitBuiltinPredicate {
    #[doc(hidden)]
    pub fn from_symbol_value(value: Value, mode: SymbolMode) -> Option<Self> {
        value.as_symbol_name(mode)?.parse().ok()
    }

    #[doc(hidden)]
    pub fn matches_node(self, node: tree_sitter::Node<'_>) -> bool {
        match self {
            Self::Named => node.is_named(),
            Self::Anonymous => !node.is_named(),
        }
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum TreesitBooleanPredicate {
    Not,
    Or,
    And,
}

impl TreesitBooleanPredicate {
    #[doc(hidden)]
    pub fn from_symbol_value(value: Value, mode: SymbolMode) -> Option<Self> {
        value.as_symbol_name(mode)?.parse().ok()
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
enum TreesitPatternKeyword {
    #[strum(serialize = ":anchor")]
    Anchor,
    #[strum(serialize = ":?")]
    Question,
    #[strum(serialize = ":*")]
    Star,
    #[strum(serialize = ":+")]
    Plus,
    #[strum(serialize = ":equal")]
    Equal,
    #[strum(serialize = ":eq?")]
    EqQuestion,
    #[strum(serialize = ":match")]
    Match,
    #[strum(serialize = ":match?")]
    MatchQuestion,
    #[strum(serialize = ":pred")]
    Pred,
    #[strum(serialize = ":pred?")]
    PredQuestion,
}

impl TreesitPatternKeyword {
    #[doc(hidden)]
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[doc(hidden)]
    pub fn expansion(self) -> &'static str {
        match self {
            Self::Anchor => ".",
            Self::Question => "?",
            Self::Star => "*",
            Self::Plus => "+",
            Self::Equal | Self::EqQuestion => "#eq?",
            Self::Match | Self::MatchQuestion => "#match?",
            Self::Pred | Self::PredQuestion => "#pred?",
        }
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// The suffixes `treesit_load_language_push_for_each_suffix` tries.
///
/// GNU reads the Lisp variable `dynamic-library-suffixes` at call time
/// (src/treesit.c:701-715: `suffixes = Vdynamic_library_suffixes`), and that
/// variable's startup value is `MODULES_SUFFIX` followed by
/// `MODULES_SECONDARY_SUFFIX` (src/lread.c:5640-5645) -- on darwin
/// `(".dylib" ".so")`, on GNU/Linux `(".so" "")`.  Hardcoding one suffix
/// dropped the darwin secondary `.so` grammars and the no-suffix probe.
fn dynamic_library_suffixes_for_eval(eval: &super::eval::Context) -> Vec<String> {
    match super::misc_eval::dynamic_or_global_symbol_value(eval, "dynamic-library-suffixes") {
        Some(value) => list_value_to_strings(Some(value)),
        // The variable is seeded by the evaluator's startup constructor; an
        // unbound value (a bare Context) still means the configured default.
        None => crate::emacs_core::lread::dynamic_library_suffixes_for_os(std::env::consts::OS)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

/// One `dynlib_open` probe path.
///
/// Two birthplaces, both GNU treesit.c:
/// - [`LibraryProbe::system_loader_name`] leaves the bare
///   `libtree-sitter-<lang><suffix>` relative on purpose -- those probes go
///   through the system loader's own search (:793).
/// - [`LibraryProbe::under_directory`] runs the directory-joined base through
///   `expand-file-name` (:797 for `user-emacs-directory`, :807 for
///   `treesit-extra-load-path`). The expansion resolves `~` against $HOME and
///   relative directories against the cwd, exactly like every Lisp file API.
///   `dynlib_open`/`dlopen` does NEITHER, so handing it the raw
///   `"~/.config/emacs/"` string reported every installed grammar as
///   `not-found` while GNU loaded the same files (issue #413).
///
/// The versioned-suffix fan-out only runs on an existing probe
/// ([`LibraryProbe::versioned_variants`]), so an unexpanded directory cannot
/// reach the loader again.
struct LibraryProbe(String);

impl LibraryProbe {
    #[doc(hidden)]
    pub fn system_loader_name(base: &str) -> Self {
        Self(base.to_owned())
    }

    #[doc(hidden)]
    pub fn under_directory(dir: &str, joined_base: &str) -> Self {
        Self(
            crate::emacs_core::eval::data::file_name_expand::expand_file_name(
                joined_base,
                Some(dir),
            ),
        )
    }

    #[doc(hidden)]
    pub fn versioned_variants(self, suffix: &str) -> impl Iterator<Item = Self> {
        posix_versioned_candidates(&self.0, suffix)
            .into_iter()
            .map(Self)
    }
}

fn posix_versioned_candidates(base: &str, suffix: &str) -> Vec<String> {
    // GNU wraps the whole versioned fan-out in `#ifndef WINDOWSNT`
    // (src/treesit.c:710-733): every Posix build, macOS included, probes the
    // `.0`, `.0.0` and `<abi>.0` names.
    #[cfg(unix)]
    {
        let mut out = vec![format!("{base}{suffix}")];
        out.push(format!("{base}{suffix}.0"));
        out.push(format!("{base}{suffix}.0.0"));
        for version in MIN_COMPATIBLE_LANGUAGE_VERSION..=LANGUAGE_VERSION {
            out.push(format!("{base}{suffix}.{version}.0"));
        }
        out
    }
    #[cfg(not(unix))]
    {
        vec![format!("{base}{suffix}")]
    }
}

fn parse_symbol_arg(name: &str, value: &Value, mode: SymbolMode) -> Result<SymId, Flow> {
    if value.is_nil() {
        return Ok(NIL_SYM_ID);
    }
    value.as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::symbol("symbolp"),
                *value,
                Value::from_sym_id(intern(name)),
            ],
        )
    })
}

fn expect_symbol_or_nil(name: &str, value: Value, mode: SymbolMode) -> Result<Value, Flow> {
    if value.is_nil() || value.as_symbol_name(mode).is_some() {
        Ok(value)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::symbol("symbolp"),
                value,
                Value::from_sym_id(intern(name)),
            ],
        ))
    }
}

fn parser_type_error(name: &str, value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![
            Value::symbol("treesit-parser-p"),
            value,
            Value::from_sym_id(intern(name)),
        ],
    )
}

fn node_type_error(_name: &str, value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("treesit-node-p"), value],
    )
}

fn query_type_error(name: &str, value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![
            Value::symbol("treesit-query-p"),
            value,
            Value::from_sym_id(intern(name)),
        ],
    )
}

fn compiled_query_type_error(name: &str, value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![
            Value::symbol("treesit-compiled-query-p"),
            value,
            Value::from_sym_id(intern(name)),
        ],
    )
}

fn parser_deleted_error(value: Value) -> Flow {
    signal(LispCondition::TreesitParserDeleted, vec![value])
}

#[cfg(test)]
thread_local! {
    static TREESIT_REPARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_treesit_reparse_count() {
    TREESIT_REPARSES.set(0);
}

#[cfg(test)]
fn treesit_reparse_count() -> usize {
    TREESIT_REPARSES.get()
}

/// GNU `treesit_read_buffer`: hand tree-sitter the buffer bytes in place.
///
/// `byte_offset` is relative to the parser's visible window (GNU
/// `visible_beg`).  The slice runs to the gap or to the window end,
/// whichever comes first, and is empty at or past the window end, which is
/// how tree-sitter learns the input is over.  Tree-sitter consumes each
/// slice before asking for the next, and nothing mutates the buffer while a
/// parse runs, so the slice only has to outlive one callback.
///
/// This replaced copying the whole accessible region into a fresh string
/// for every reparse (and retaining it for position lookups): on the
/// rust-lsp-typing workload that was a 250 KB copy per keystroke.
fn treesit_read_buffer(
    buffer: &neovm_edit::buffer::Buffer,
    visible: EmacsByteRange,
    byte_offset: usize,
) -> &[u8] {
    let Some(pos) = visible.start().get().checked_add(byte_offset) else {
        return &[];
    };
    let end = visible.end().get();
    if pos >= end {
        return &[];
    }
    let Some((window_start, base, len)) = buffer.contiguous_window_at(pos) else {
        return &[];
    };
    let offset = pos - window_start;
    let available = (len - offset).min(end - pos);
    // SAFETY: `contiguous_window_at` returned a physical window containing
    // logical byte `pos`; `available` stays inside that window and inside
    // the visible range, and the buffer is not mutated during the parse.
    unsafe { std::slice::from_raw_parts(base.add(offset), available) }
}

/// The bytes a parser's tree was built from, re-read from the buffer over
/// the tree's visible window.
#[cfg(test)]
fn parser_input_for_test(eval: &super::eval::Context, parser_id: u64) -> Option<LispString> {
    let parser = eval.treesit.parser(parser_id)?;
    let tree = parser.tree()?;
    let buffer = eval.edit.buffers.get(parser.orig_buffer_id())?;
    Some(buffer.buffer_substring_lisp_string_no_properties_range(tree.visible()))
}

fn node_outdated_error(value: Value) -> Flow {
    signal(LispCondition::TreesitNodeOutdated, vec![value])
}

fn node_buffer_killed_error(value: Value) -> Flow {
    signal(LispCondition::TreesitNodeBufferKilled, vec![value])
}

fn treesit_parse_error(value: Value) -> Flow {
    signal(LispCondition::TreesitParseError, vec![value])
}

fn treesit_query_error(message: impl Into<String>) -> Flow {
    signal(
        LispCondition::TreesitQueryError,
        vec![Value::string(message.into())],
    )
}

fn treesit_query_error_from_query(err: tree_sitter::QueryError) -> Flow {
    signal(
        LispCondition::TreesitQueryError,
        vec![
            Value::string(err.message),
            Value::fixnum(err.offset as i64),
            Value::fixnum(err.row as i64),
            Value::fixnum(err.column as i64),
        ],
    )
}

fn list_value_to_strings(value: Option<Value>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    neovm_value::value::list_to_vec(&value)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| item.as_str_owned())
        .collect()
}

fn list_assoc_symbol_key(value: Option<Value>, key: SymId, mode: SymbolMode) -> Option<Vec<Value>> {
    let list = neovm_value::value::list_to_vec(&value?)?;
    for entry in list {
        let items = neovm_value::value::list_to_vec(&entry)?;
        let Some(lang) = items.first().and_then(|v| v.as_symbol_id(mode)) else {
            continue;
        };
        if lang == key {
            return Some(items);
        }
    }
    None
}

/// GNU `resolve_language_symbol` (`src/treesit.c:656-662`):
/// look up `language` by `eq` in `treesit-language-remap-alist` (an alist of
/// `(LANGUAGE-A . LANGUAGE-B)` dotted pairs) and return its `cdr`, or
/// `language` when no entry matches.
///
/// Reuses `builtin_assq_values` so cycle detection (`circular-list`) and
/// improper-list diagnostics (`(wrong-type-argument listp ALIST)`) match GNU's
/// `Fassoc` (`FOR_EACH_TAIL` + `CHECK_LIST_END (tail, alist)`).
fn resolve_language_symbol(
    eval: &mut super::eval::Context,
    language: Value,
) -> Result<Value, Flow> {
    if language.is_heap_object() {
        let saved_roots = eval.save_eval_temp_roots();
        eval.push_eval_temp_root(language);
        let quit = eval.maybe_quit();
        eval.restore_eval_temp_roots(saved_roots);
        quit?;
    } else {
        eval.maybe_quit()?;
    }
    let Some(alist) =
        super::misc_eval::dynamic_or_global_symbol_value(eval, "treesit-language-remap-alist")
    else {
        return Ok(language);
    };
    let entry = neovm_value::list_scan::builtin_assq_values(
        language,
        alist,
        eval.symbols_with_pos_enabled,
    )?;
    if entry.is_nil() {
        Ok(language)
    } else {
        Ok(entry.cons_cdr())
    }
}

/// GNU `Ftreesit_parser_create` (`src/treesit.c:2387-2388`):
/// resolve `treesit-language-remap-alist` and enforce `CHECK_SYMBOL`.
fn resolve_parser_language_symbol(
    eval: &mut super::eval::Context,
    language: Value,
) -> Result<SymId, Flow> {
    let remapped = resolve_language_symbol(eval, language)?;
    remapped.as_symbol_id(eval.symbol_mode()).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), remapped],
        )
    })
}

/// GNU `treesit_ensure_query_compiled` (`src/treesit.c:2182-2189`):
/// resolve `treesit-language-remap-alist` and signal `treesit-query-error`
/// when the remapped value is not a symbol.
fn resolve_query_language_symbol(
    eval: &mut super::eval::Context,
    language: Value,
) -> Result<SymId, Flow> {
    let remapped = resolve_language_symbol(eval, language)?;
    remapped.as_symbol_id(eval.symbol_mode()).ok_or_else(|| {
        signal(
            LispCondition::TreesitQueryError,
            vec![Value::string("Invalid language symbol"), remapped],
        )
    })
}

fn language_requires_linecol_tracking(
    eval: &super::eval::Context,
    remapped_language: SymId,
) -> bool {
    let Some(languages) = super::misc_eval::dynamic_or_global_symbol_value(
        eval,
        "treesit-languages-require-line-column-tracking",
    ) else {
        return false;
    };
    neovm_value::value::list_to_vec(&languages)
        .unwrap_or_default()
        .into_iter()
        .any(|value| {
            value
                .as_symbol_id(eval.symbol_mode())
                .is_some_and(|name| name == remapped_language)
        })
}

fn treesit_override_names(
    eval: &super::eval::Context,
    language: SymId,
) -> Option<(String, String)> {
    let overrides =
        super::misc_eval::dynamic_or_global_symbol_value(eval, "treesit-load-name-override-list");
    let items = list_assoc_symbol_key(overrides, language, eval.symbol_mode())?;
    let lib_name = items.get(1)?.as_str_owned()?;
    let c_symbol = items.get(2)?.as_str_owned()?;
    Some((lib_name, c_symbol))
}

fn treesit_user_emacs_dir(eval: &super::eval::Context) -> Option<String> {
    super::misc_eval::dynamic_or_global_symbol_value(eval, "user-emacs-directory")
        .and_then(|value| value.as_str_owned())
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn treesit_candidate_paths(eval: &super::eval::Context, language: SymId) -> Vec<String> {
    let language_name = resolve_sym(language);
    let default_lib_base = format!("libtree-sitter-{language_name}");
    let default_c_symbol = format!("tree_sitter_{}", language_name.replace('-', "_"));
    let (lib_base_name, _c_symbol) =
        treesit_override_names(eval, language).unwrap_or((default_lib_base, default_c_symbol));

    let mut candidates = Vec::new();
    let suffixes = dynamic_library_suffixes_for_eval(eval);

    // GNU 31.1 searches explicit paths, then the user directory, then the system loader.
    for dir in list_value_to_strings(super::misc_eval::dynamic_or_global_symbol_value(
        eval,
        "treesit-extra-load-path",
    )) {
        for suffix in &suffixes {
            candidates.extend(
                LibraryProbe::under_directory(&dir, &lib_base_name)
                    .versioned_variants(suffix)
                    .collect::<Vec<_>>(),
            );
        }
    }

    if let Some(user_emacs_dir) = treesit_user_emacs_dir(eval) {
        let joined = format!("tree-sitter/{lib_base_name}");
        for suffix in &suffixes {
            candidates.extend(
                LibraryProbe::under_directory(&user_emacs_dir, &joined)
                    .versioned_variants(suffix)
                    .collect::<Vec<_>>(),
            );
        }
    }

    for suffix in &suffixes {
        candidates.extend(
            LibraryProbe::system_loader_name(&lib_base_name)
                .versioned_variants(suffix)
                .collect::<Vec<_>>(),
        );
    }

    candidates.into_iter().map(|probe| probe.0).collect()
}

/// Only failure to open a candidate permits searching the next path. Once a
/// library opens, GNU reports its entry-point or ABI failure to the caller.
enum GrammarLoadError {
    Open(libloading::Error),
    Symbol(libloading::Error),
    IncompatibleLanguage { abi_version: usize },
}

/// Core-side owner of a loaded grammar library.  The orphan rule forbids
/// implementing the text-side retention marker directly on
/// `libloading::Library`, so the loader wraps it here and the text layer sees
/// only `RetainedLibrary` (which keeps the shared object alive for as long as
/// the `Language` created from it is in use).
#[allow(dead_code)] // retention only: the library is never read, only dropped
struct LoadedGrammarLibrary(libloading::Library);

impl runtime::RetainedNativeLibrary for LoadedGrammarLibrary {}

fn load_language_from_path(
    path: &str,
    c_symbol: &str,
) -> Result<runtime::LoadedLanguage, GrammarLoadError> {
    let library = unsafe { Library::new(path) }.map_err(GrammarLoadError::Open)?;
    let symbol_name = format!("{c_symbol}\0");
    let lang_fn = unsafe {
        library
            .get::<unsafe extern "C" fn() -> *const ()>(symbol_name.as_bytes())
            .map_err(GrammarLoadError::Symbol)?
    };
    let language = Language::new(unsafe { LanguageFn::from_raw(*lang_fn) });
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|_| GrammarLoadError::IncompatibleLanguage {
            abi_version: language.abi_version(),
        })?;
    let filename =
        neovm_value::system_vocab::host_path::canonicalize_host_path(std::path::Path::new(path))
            .ok()
            .map(|resolved| resolved.to_string_lossy().into_owned())
            .or_else(|| Some(path.to_owned()));
    Ok(runtime::LoadedLanguage::from_loaded_parts(
        language,
        filename,
        Some(runtime::RetainedLibrary::from_native_library(Box::new(
            LoadedGrammarLibrary(library),
        ))),
    ))
}

fn load_language(
    eval: &mut super::eval::Context,
    language: SymId,
) -> Result<(Language, Option<String>), Value> {
    if let Some((loaded, filename)) = eval.treesit.loaded_language(language) {
        return Ok((loaded, filename));
    }

    let language_name = resolve_sym(language);
    let default_lib_base = format!("libtree-sitter-{language_name}");
    let default_c_symbol = format!("tree_sitter_{}", language_name.replace('-', "_"));
    let (_lib_base_name, c_symbol) =
        treesit_override_names(eval, language).unwrap_or((default_lib_base, default_c_symbol));

    let candidates = treesit_candidate_paths(eval, language);
    let mut errors = Vec::new();
    for candidate in candidates {
        match load_language_from_path(&candidate, &c_symbol) {
            Ok(loaded) => {
                let result = (loaded.language().clone(), loaded.filename().clone());
                eval.treesit.cache_loaded_language(language, loaded);
                return Ok(result);
            }
            Err(GrammarLoadError::Open(error)) => errors.push(error.to_string()),
            Err(GrammarLoadError::Symbol(error)) => {
                return Err(Value::list(vec![
                    Value::symbol("symbol-error"),
                    Value::string(error.to_string()),
                ]));
            }
            Err(GrammarLoadError::IncompatibleLanguage { abi_version }) => {
                return Err(Value::list(vec![
                    Value::symbol("language-grammar-version-mismatch"),
                    Value::string(format!(
                        "{candidate}'s ABI version is {abi_version}, but supported versions are \
                         {MIN_COMPATIBLE_LANGUAGE_VERSION}-{LANGUAGE_VERSION}"
                    )),
                ]));
            }
        }
    }

    Err(Value::list(
        std::iter::once(Value::symbol("not-found"))
            .chain(errors.into_iter().map(Value::string))
            .collect(),
    ))
}

fn resolve_buffer_ids(
    eval: &super::eval::Context,
    arg: Option<&Value>,
) -> Result<(BufferId, BufferId, Value), Flow> {
    let orig_id = match arg {
        None => eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        Some(value) if value.is_nil() => eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        Some(value) => expect_buffer_id(value)?,
    };
    let orig_buffer = eval
        .edit
        .buffers
        .get(orig_id)
        .ok_or_else(|| signal("error", vec![Value::string("Selecting deleted buffer")]))?;
    let root_id = orig_buffer.base_buffer().unwrap_or(orig_id);
    Ok((orig_id, root_id, Value::make_buffer(orig_id)))
}

fn parser_record_slot(parser: Value, index: usize) -> Result<Value, Flow> {
    parser
        .as_record_data()
        .and_then(|items| items.get(index))
        .ok_or_else(|| parser_type_error("treesit-parser-slot", parser))
}

fn query_record_slot(query: Value, index: usize) -> Result<Value, Flow> {
    query
        .as_record_data()
        .and_then(|items| items.get(index))
        .ok_or_else(|| compiled_query_type_error("treesit-query-slot", query))
}

fn query_like_p(value: Value) -> bool {
    runtime::is_compiled_query(value) || value.is_cons() || value.is_string()
}

fn expect_parser_id(name: &str, value: Value) -> Result<u64, Flow> {
    runtime::parser_id(value).ok_or_else(|| parser_type_error(name, value))
}

fn expect_live_parser_id(
    eval: &super::eval::Context,
    name: &str,
    value: Value,
) -> Result<u64, Flow> {
    let id = expect_parser_id(name, value)?;
    let Some(entry) = eval.treesit.parser(id) else {
        return Err(parser_deleted_error(value));
    };
    if entry.deleted() {
        return Err(parser_deleted_error(value));
    }
    Ok(id)
}

#[derive(Clone, Copy)]
struct NodeHandle {
    parser_id: u64,
    raw: tree_sitter::ffi::TSNode,
    reparse_epoch: u64,
}

fn expect_node_handle(
    eval: &super::eval::Context,
    name: &str,
    value: Value,
) -> Result<NodeHandle, Flow> {
    let Some(id) = runtime::node_id(value) else {
        return Err(node_type_error(name, value));
    };
    let Some(entry) = eval.treesit.node(id) else {
        return Err(node_outdated_error(value));
    };
    Ok(NodeHandle {
        parser_id: entry.parser_id(),
        raw: entry.raw(),
        reparse_epoch: entry.reparse_epoch(),
    })
}

fn ensure_current_node(
    eval: &super::eval::Context,
    name: &str,
    value: Value,
) -> Result<NodeHandle, Flow> {
    let handle = expect_node_handle(eval, name, value)?;
    let Some(parser) = eval.treesit.parser(handle.parser_id) else {
        return Err(node_outdated_error(value));
    };
    if parser.reparse_epoch() != handle.reparse_epoch {
        return Err(node_outdated_error(value));
    }
    if eval.edit.buffers.get(parser.orig_buffer_id()).is_none() {
        return Err(node_buffer_killed_error(value));
    }
    Ok(handle)
}

fn parser_live_p(eval: &super::eval::Context, parser_id: u64) -> bool {
    let Some(parser) = eval.treesit.parser(parser_id) else {
        return false;
    };
    !parser.deleted() && eval.edit.buffers.get(parser.orig_buffer_id()).is_some()
}

fn make_node_value_for_parser(
    eval: &mut super::eval::Context,
    parser_id: u64,
    node: tree_sitter::Node<'_>,
) -> Value {
    let (parser_value, reparse_epoch) = {
        let parser = eval
            .treesit
            .parser(parser_id)
            .expect("parser should exist while creating node value");
        (parser.value(), parser.reparse_epoch())
    };
    let id = eval.treesit.insert_node(parser_id, node, reparse_epoch);
    runtime::make_node_value(id, parser_value, reparse_epoch)
}

fn treesit_check_position(buf: &Buffer, value: Value) -> Result<i64, Flow> {
    let pos = expect_int(&value)?;
    let accessible_chars = buf.accessible_char_region();
    let min = accessible_chars.start_lisp().as_i64();
    let max = accessible_chars.end_lisp().as_i64();
    if pos < min || pos > max {
        return Err(signal(LispCondition::ArgsOutOfRange, vec![value]));
    }
    Ok(pos)
}

fn lisp_pos_to_relative_byte(buf: &Buffer, pos: i64) -> usize {
    buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(pos))
        .saturating_offset_from(buf.accessible_emacs_byte_region().start())
        .get()
}

fn treesit_position_to_relative_byte(buf: &Buffer, value: Value) -> Result<usize, Flow> {
    let pos = treesit_check_position(buf, value)?;
    Ok(lisp_pos_to_relative_byte(buf, pos))
}

fn treesit_invalid_range(ranges: Value) -> Flow {
    signal(
        "treesit-range-invalid",
        vec![
            Value::string("RANGE is either overlapping, out-of-order or out-of-range"),
            ranges,
        ],
    )
}

fn expect_treesit_range_fixnum(value: Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), value],
        )),
    }
}

fn validate_treesit_included_range(
    buf: &Buffer,
    range: Value,
    ranges: Value,
    last_point: &mut i64,
) -> Result<(i64, i64), Flow> {
    if !range.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), range],
        ));
    }
    let beg = expect_treesit_range_fixnum(range.cons_car())?;
    let end = expect_treesit_range_fixnum(range.cons_cdr())?;
    let point_max = buf.accessible_char_region().end_lisp().as_i64();
    if *last_point <= beg && beg <= end && end <= point_max {
        *last_point = end;
        Ok((beg, end))
    } else {
        Err(treesit_invalid_range(ranges))
    }
}

/// GNU `treesit_node_start` / `treesit_node_end`: a tree byte offset is
/// relative to the parser's visible window, and the character position is
/// read off the live buffer (`buf_bytepos_to_charpos (buffer, byte +
/// visible_beg)`), never off a retained copy of the parsed text.  A stale
/// offset past the current end of text clamps there, as GNU's does.
fn byte_offset_to_lisp_pos(buf: &Buffer, visible_start: EmacsBytePos, byte_offset: usize) -> Value {
    let byte_pos = visible_start.get().saturating_add(byte_offset);
    Value::fixnum(
        buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(byte_pos))
            .to_lisp()
            .as_i64(),
    )
}

/// The visible-window start a parser's tree offsets are relative to.
fn parser_visible_start(parser: &runtime::ParserEntry) -> Option<EmacsBytePos> {
    parser.tree().map(|tree| tree.visible().start())
}

struct ParserReparseRequest {
    parser_value: Value,
    orig_buffer_id: BufferId,
    current_revision: ParserInputRevision,
    kind: ParserReparseKind,
    /// Buffer byte window the new tree will cover -- GNU's `visible_beg` /
    /// `visible_end` after `treesit_sync_visible_region`.
    visible: EmacsByteRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChangedRangeCollection {
    Ignore,
    Collect,
}

fn parser_reparse_request(
    eval: &mut super::eval::Context,
    parser_id: u64,
) -> Result<Option<ParserReparseRequest>, Flow> {
    let (parser_value, orig_buffer_id) = {
        let parser = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| signal("error", vec![Value::string("Missing tree-sitter parser")]))?;
        if parser.deleted() {
            return Err(parser_deleted_error(parser.value()));
        }
        (parser.value(), parser.orig_buffer_id())
    };

    let current_revision = {
        let buffer = eval.edit.buffers.get(orig_buffer_id).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
        ParserInputRevision::for_buffer(buffer)
    };

    // GNU catches up with the narrowing situation before it consults
    // `need_reparse`, because syncing can set it (`src/treesit.c:1908-1914`).
    {
        let buffer = eval.edit.buffers.get(orig_buffer_id).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
        eval.treesit.sync_visible_region(parser_id, buffer);
    }

    let reparse_kind = {
        let parser = eval
            .treesit
            .parser_mut(parser_id)
            .ok_or_else(|| signal("error", vec![Value::string("Missing tree-sitter parser")]))?;
        if parser.tree().is_none() {
            parser.set_freshness(ParserFreshness::Unparsed);
        }
        parser.freshness().reparse_kind(current_revision)
    };
    let Some(reparse_kind) = reparse_kind else {
        return Ok(None);
    };
    let visible = {
        let buffer = eval.edit.buffers.get(orig_buffer_id).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
        buffer.accessible_emacs_byte_range()
    };
    Ok(Some(ParserReparseRequest {
        parser_value,
        orig_buffer_id,
        current_revision,
        kind: reparse_kind,
        visible,
    }))
}

fn ensure_parser_reparsed(
    eval: &mut super::eval::Context,
    parser_id: u64,
    changed_range_collection: ChangedRangeCollection,
) -> Result<Option<Vec<runtime::SourceByteRange>>, Flow> {
    let Some(request) = parser_reparse_request(eval, parser_id)? else {
        return Ok(None);
    };

    let changed_ranges = {
        let buffer = eval
            .edit
            .buffers
            .get(request.orig_buffer_id)
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Parser buffer has been killed")],
                )
            })?;
        #[cfg(test)]
        TREESIT_REPARSES.with(|count| count.set(count.get() + 1));
        // Issue #131: feed the parser the exact Emacs bytes so byte offsets
        // match the buffer and real PUA glyphs / eight-bit bytes survive --
        // read in place, gap-aware, as GNU's `treesit_read_buffer` does.
        // The old-tree clone stays inside `reparse_parser`.
        let visible = request.visible;
        let mut read_buffer = |byte_offset: usize, _position: Point| {
            treesit_read_buffer(buffer, visible, byte_offset)
        };
        eval.treesit
            .reparse_parser(
                parser_id,
                request.visible,
                request.current_revision,
                matches!(request.kind, ParserReparseKind::Incremental),
                changed_range_collection == ChangedRangeCollection::Collect,
                &mut read_buffer,
            )
            .map_err(|()| treesit_parse_error(request.parser_value))?
    };
    // `TreeSitterManager::reparse_parser` owns clearing `self.nodes` for
    // `parser_id` and bumping `reparse_epoch`; eval-side handles continue to
    // gate reads on `parser.reparse_epoch() == handle.reparse_epoch`.
    Ok(Some(changed_ranges))
}

fn ensure_parser_parsed(eval: &mut super::eval::Context, parser_id: u64) -> Result<(), Flow> {
    let _ = ensure_parser_reparsed(eval, parser_id, ChangedRangeCollection::Ignore)?;
    Ok(())
}

fn ensure_query_compiled(eval: &mut super::eval::Context, query: Value) -> Result<(), Flow> {
    let id = runtime::query_id(query)
        .ok_or_else(|| compiled_query_type_error("treesit-query-compile", query))?;
    if eval
        .treesit
        .query(id)
        .and_then(|entry| entry.compiled())
        .is_some()
    {
        return Ok(());
    }

    let language = query_record_slot(query, QUERY_SLOT_LANGUAGE)?;
    let _language_sym = parse_symbol_arg("treesit-query-compile", &language, eval.symbol_mode())?;
    let remapped_sym = resolve_query_language_symbol(eval, language)?;
    let source = query_record_slot(query, QUERY_SLOT_SOURCE)?;
    let source_string = expand_query_value("treesit-query-compile", source, eval.symbol_mode())?;

    let (lang, _) = load_language(eval, remapped_sym)
        .map_err(|detail| signal_with_data("treesit-load-language-error", detail))?;
    let compiled =
        runtime::EmacsQuery::new(&lang, &source_string).map_err(treesit_query_error_from_query)?;
    let query_entry = eval
        .treesit
        .query_mut(id)
        .ok_or_else(|| compiled_query_type_error("treesit-query-compile", query))?;
    query_entry.set_compiled(Some(compiled));
    Ok(())
}

fn ensure_parser_parsed_with_changes(
    eval: &mut super::eval::Context,
    parser_id: u64,
) -> Result<Option<Vec<runtime::SourceByteRange>>, Flow> {
    ensure_parser_reparsed(eval, parser_id, ChangedRangeCollection::Collect)
}

fn expand_query_string(source: &str) -> String {
    let mut expanded = String::with_capacity(source.len() + 2);
    expanded.push('"');
    for ch in source.chars() {
        match ch {
            '\0' => expanded.push_str("\\0"),
            '\n' => expanded.push_str("\\n"),
            '\r' => expanded.push_str("\\r"),
            '\t' => expanded.push_str("\\t"),
            '"' | '\\' => {
                expanded.push('\\');
                expanded.push(ch);
            }
            _ => expanded.push(ch),
        }
    }
    expanded.push('"');
    expanded
}

fn pattern_keyword_expansion(name: &str) -> Option<&'static str> {
    TreesitPatternKeyword::from_symbol_name(name).map(TreesitPatternKeyword::expansion)
}

// GNU treesit.el matches pattern keywords with pcase structural equality,
// rather than SYMBOLP/XSYMBOL; positioned atoms retain their printed form.
fn expand_pattern_value(pattern: Value, mode: SymbolMode) -> Result<String, Flow> {
    if let Some(name) = pattern.as_bare_symbol_name()
        && let Some(expanded) = pattern_keyword_expansion(name)
    {
        return Ok(expanded.to_string());
    }

    if let Some(text) = pattern.as_str_owned() {
        return Ok(expand_query_string(&text));
    }

    if let Some(items) = pattern.as_vector_data() {
        let mut pieces = Vec::with_capacity(items.len());
        for item in items {
            pieces.push(expand_pattern_value(item, mode)?);
        }
        return Ok(format!("[{}]", pieces.join(" ")));
    }

    // GNU: only a VECTOR or a non-empty CONS takes the recursive arm —
    // `nil` is neither (NILP), so it falls through to prin1_to_string and
    // expands to `nil` (the anonymous node marker). Treating nil as an
    // empty list produced `()`, a node pattern with no type name that
    // matches nothing (issue #416).
    if let Some(items) = neovm_value::value::list_to_vec(&pattern)
        && !pattern.is_nil()
    {
        let mut pieces = Vec::with_capacity(items.len());
        for item in items {
            pieces.push(expand_pattern_value(item, mode)?);
        }
        return Ok(format!("({})", pieces.join(" ")));
    }

    Ok(crate::emacs_core::print::print_value(&pattern))
}

fn expand_query_value(
    caller: &'static str,
    query: Value,
    mode: SymbolMode,
) -> Result<String, Flow> {
    if let Some(source) = query.as_str_owned() {
        return Ok(source);
    }
    if let Some(items) = neovm_value::value::list_to_vec(&query) {
        let mut pieces = Vec::with_capacity(items.len());
        for item in items {
            pieces.push(expand_pattern_value(item, mode)?);
        }
        return Ok(pieces.join(" "));
    }
    Err(query_type_error(caller, query))
}

/// Line and column (1-based; the column counts bytes) of `byte_offset`
/// within the accessible region, advanced from `hint` when it lies at or
/// before the target -- GNU `treesit_linecol_of_pos`.  Only the bytes
/// between the hint and the target are read from the buffer.
fn byte_offset_to_linecol(
    buffer: &Buffer,
    byte_offset: usize,
    hint: runtime::LineColCache,
) -> runtime::LineColCache {
    let accessible = buffer.accessible_emacs_byte_range();
    let target = byte_offset.min(accessible.len().get());
    let (mut line, mut col, from) = if hint.bytepos() <= target && hint.line() > 0 && hint.col() > 0
    {
        (hint.line(), hint.col(), hint.bytepos())
    } else {
        (1, 1, 0)
    };
    let base = accessible.start().get();
    let span = buffer.buffer_substring_bytes_range(EmacsByteRange::new(
        EmacsBytePos::new(base + from),
        EmacsBytePos::new(base + target),
    ));
    for byte in span {
        if byte == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }

    runtime::LineColCache::from_parts(line, col, target)
}

fn query_range_bytes(
    buf: &Buffer,
    args: &[Value],
    beg_index: usize,
    end_index: usize,
) -> Result<Option<std::ops::Range<usize>>, Flow> {
    let Some(beg) = args.get(beg_index).copied() else {
        return Ok(None);
    };
    let Some(end) = args.get(end_index).copied() else {
        return Ok(None);
    };
    if beg.is_nil() || end.is_nil() {
        return Ok(None);
    }
    let start = treesit_position_to_relative_byte(buf, beg)?;
    let finish = treesit_position_to_relative_byte(buf, end)?;
    Ok(Some(start..finish))
}

fn changed_ranges_to_lisp(
    eval: &super::eval::Context,
    parser_id: u64,
    changed_ranges: &[runtime::SourceByteRange],
) -> Result<Value, Flow> {
    let parser = eval
        .treesit
        .parser(parser_id)
        .ok_or_else(|| signal("error", vec![Value::string("Missing tree-sitter parser")]))?;
    let buf = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
    let visible_start =
        parser_visible_start(parser).ok_or_else(|| treesit_parse_error(parser.value()))?;
    Ok(Value::list(
        changed_ranges
            .iter()
            .map(|range| {
                Value::cons(
                    byte_offset_to_lisp_pos(buf, visible_start, range.start()),
                    byte_offset_to_lisp_pos(buf, visible_start, range.end()),
                )
            })
            .collect(),
    ))
}

#[derive(Clone, Copy)]
struct ResolvedNodeInput {
    parser_id: u64,
    parser_value: Value,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    node_value: Value,
    node_raw: tree_sitter::ffi::TSNode,
}

fn resolve_node_input(
    eval: &mut super::eval::Context,
    value: Value,
    caller: &str,
) -> Result<ResolvedNodeInput, Flow> {
    if runtime::is_node(value) {
        let handle = ensure_current_node(eval, caller, value)?;
        let parser = eval
            .treesit
            .parser(handle.parser_id)
            .ok_or_else(|| node_outdated_error(value))?;
        return Ok(ResolvedNodeInput {
            parser_id: handle.parser_id,
            parser_value: parser.value(),
            node_value: value,
            node_raw: handle.raw,
        });
    }

    if runtime::is_parser(value) {
        let parser_id = expect_live_parser_id(eval, caller, value)?;
        ensure_parser_parsed(eval, parser_id)?;
        let root_raw = {
            let parser = eval
                .treesit
                .parser(parser_id)
                .ok_or_else(|| parser_deleted_error(value))?;
            parser
                .root_raw()
                .ok_or_else(|| treesit_parse_error(value))?
        };
        let node_value = make_node_value_for_parser(eval, parser_id, unsafe {
            tree_sitter::Node::from_raw(root_raw)
        });
        return resolve_node_input(eval, node_value, caller);
    }

    if value.as_symbol_name(eval.symbol_mode()).is_some() {
        let parser =
            builtin_treesit_parser_create(eval, vec![value, Value::NIL, Value::NIL, Value::NIL])?;
        return resolve_node_input(eval, parser, caller);
    }

    Err(node_type_error(caller, value))
}

fn lookup_thing_definition(
    eval: &super::eval::Context,
    language_symbol: Value,
    thing_symbol: Value,
) -> Option<Value> {
    let language_name = language_symbol.as_symbol_name(eval.symbol_mode())?;
    let thing_name = thing_symbol.as_symbol_name(eval.symbol_mode())?;
    let settings =
        super::misc_eval::dynamic_or_global_symbol_value(eval, "treesit-thing-settings")?;
    let find_entry = |mut alist: Value, key: &str| {
        while alist.is_cons() {
            let entry = alist.cons_car();
            if entry.is_cons() && entry.cons_car().as_symbol_name(eval.symbol_mode()) == Some(key) {
                return Some(entry);
            }
            alist = alist.cons_cdr();
        }
        None
    };

    let language_entry = find_entry(settings, language_name)?;
    let definition_entry = find_entry(language_entry.cons_cdr(), thing_name)?;
    let definition = definition_entry.cons_cdr();
    if definition.is_cons() {
        Some(definition.cons_car())
    } else {
        None
    }
}

fn treesit_predicate_not_found(predicate: Value) -> Flow {
    signal(LispCondition::TreesitPredicateNotFound, vec![predicate])
}

fn treesit_invalid_predicate(message: impl Into<String>, predicate: Value) -> Flow {
    signal(
        "treesit-invalid-predicate",
        vec![Value::string(message.into()), predicate],
    )
}

fn predicate_function_p(eval: &super::eval::Context, predicate: Value) -> bool {
    if predicate.is_nil() {
        return false;
    }
    if let Some(symbol) = predicate.as_symbol_id(eval.symbol_mode()) {
        return eval.obarray().symbol_function_id(symbol).is_some();
    }
    true
}

fn treesit_buffer_changed(predicate: Value) -> Flow {
    // GNU `Qtreesit_buffer_changed` (`src/treesit.c`, emacs-31.1). The data is
    // `list1(pred)`, the same shape as `treesit_pred_with_guard`.
    signal("treesit-buffer_changed", vec![predicate])
}

fn parser_tree_clone(
    eval: &super::eval::Context,
    parser_id: u64,
    node_value: Value,
) -> Result<runtime::WalkClone, Flow> {
    eval.treesit
        .parser(parser_id)
        .ok_or_else(|| node_outdated_error(node_value))?
        .walk_clone()
        .ok_or_else(|| node_outdated_error(node_value))
}

/// Epoch and edit generation captured when a walk clones the parser tree.
///
/// O(1) retarget of `TSNode.tree` is sound only while both are unchanged:
/// `ts_tree_copy` shares subtrees, but `ts_tree_edit` copy-on-writes once
/// another owner holds the tree, so an edit makes the ids diverge even
/// though `reparse_epoch` did not move.
///
/// `clone_root` is the clone root's `TSNode.id` (`&TSTree.root` of that
/// clone). It is an address, not a heap subtree, and is only compared.
#[derive(Clone, Copy)]
struct WalkShare {
    reparse_epoch: u64,
    generation: u64,
    clone_root: usize,
}

fn walk_share(eval: &super::eval::Context, parser_id: u64) -> WalkShare {
    match eval.treesit.parser(parser_id) {
        Some(parser) => WalkShare {
            reparse_epoch: parser.reparse_epoch(),
            generation: parser.generation(),
            clone_root: 0,
        },
        None => WalkShare {
            reparse_epoch: 0,
            generation: 0,
            clone_root: 0,
        },
    }
}

/// Rebind a parser's validated `raw` node onto a pre-edit `WalkClone` `tree`.
///
/// # Safety
/// `raw` must be a valid `TSNode` belonging to `parser_id`'s current tree from
/// which `tree` was cloned (`ts_tree_copy`) before any callback mutated it.
unsafe fn node_on_clone<'tree>(
    eval: &super::eval::Context,
    parser_id: u64,
    tree: &'tree runtime::WalkClone,
    raw: tree_sitter::ffi::TSNode,
    share: &mut WalkShare,
) -> tree_sitter::Node<'tree> {
    let clone_root = tree.root_node().into_raw();
    share.clone_root = clone_root.id as usize;
    let is_parser_root = eval
        .treesit
        .parser(parser_id)
        .and_then(|parser| parser.root_raw())
        .is_some_and(|root| root.id == raw.id);
    if is_parser_root {
        // A root id is the address of that tree's `TSTree.root` field, not a
        // shared heap subtree. The parser's field changes in `ts_tree_edit`.
        // The clone has its own field, which still names the pre-edit subtree.
        return tree.root_node();
    }
    let mut raw = raw;
    raw.tree = clone_root.tree;
    // SAFETY: `tree` is a `ts_tree_copy` taken before any callback in this
    // walk. A non-root id addresses a heap subtree both trees share until an
    // edit copy-on-writes the parser side. Only the tree pointer changes.
    // This stays O(1) for the imenu string-predicate case and does not use
    // `node_index_path`, which fails on zero-width and missing nodes
    // (GNU bug#60127, `src/treesit.c:4262-4268`).
    unsafe { tree_sitter::Node::from_raw(raw) }
}

fn project_node_to_parser(
    eval: &super::eval::Context,
    parser_id: u64,
    node: tree_sitter::Node<'_>,
    share: WalkShare,
) -> Option<tree_sitter::ffi::TSNode> {
    let parser = eval.treesit.parser(parser_id)?;
    let live_root = parser.root_raw()?;
    if parser.reparse_epoch() == share.reparse_epoch && parser.generation() == share.generation {
        // The clone root id dies with the clone. Publish the parser root,
        // whose id is that tree's own `TSTree.root` field.
        if node.into_raw().id as usize == share.clone_root {
            return Some(live_root);
        }
        let mut raw = node.into_raw();
        raw.tree = live_root.tree;
        return Some(raw);
    }
    let source = node.into_raw();
    let path = runtime::node_index_path(node)?;
    let mut raw = parser.node_raw_at_index_path(&path)?;
    // Keep the clone node's start byte. `ts_node_end_byte` is that start
    // plus the live subtree's size (`lib/src/node.c`). An insert that does
    // not change the subtree size leaves both ends stale, matching GNU.
    raw.context = source.context;
    Some(raw)
}

/// Wrap a validated raw `TSNode` from `parser_id`'s current tree as a Lisp
/// node value.
///
/// # Safety
/// `raw` must be a valid `TSNode` belonging to `parser_id`'s live tree.
unsafe fn make_node_value_from_raw(
    eval: &mut super::eval::Context,
    parser_id: u64,
    raw: tree_sitter::ffi::TSNode,
) -> Value {
    // SAFETY: caller guarantees `raw` belongs to `parser_id`'s live tree.
    // Publishing copies the `TSNode` and stamps the current reparse epoch.
    make_node_value_for_parser(eval, parser_id, unsafe { tree_sitter::Node::from_raw(raw) })
}

/// Pure-Rust subset of tree-sitter predicates that cannot invoke Lisp or
/// trigger GC.
///
/// Constructed via [`PurePredicate::try_parse`] (cycle-safe via canonical
/// [`neovm_value::list_scan::GnuTailCycle`] plus bounded depth and node budget)
/// and evaluated via [`PurePredicate::matches`], which takes an immutable
/// `&super::eval::Context` so calling `funcall_general(&mut self)` or mutating
/// evaluator/GC state is a compile-time error. Any predicate outside this
/// subset — including `treesit-thing-settings` symbols, Lisp callables, dotted
/// `(string . fn)` pairs, malformed/improper/cyclic boolean lists, or trees
/// exceeding the depth/node budget — parses as `None` and falls through to the
/// rooted `&mut Context` path (where [`validate_treesit_predicate`] validates
/// the full predicate up front before matching any node, matching GNU
/// `treesit_traverse_validate_predicate`, `src/treesit.c:4492-4587`).
enum PurePredicate {
    Regexp(Value),
    Builtin(TreesitBuiltinPredicate),
    Not(Box<PurePredicate>),
    Or(Vec<PurePredicate>),
    And(Vec<PurePredicate>),
}

impl PurePredicate {
    const MAX_DEPTH: usize = 16;
    const MAX_NODES: usize = 256;

    fn try_parse(eval: &super::eval::Context, predicate: Value) -> Option<Self> {
        let mut budget = Self::MAX_NODES;
        Self::try_parse_inner(eval, predicate, Self::MAX_DEPTH, &mut budget)
    }

    fn try_parse_inner(
        eval: &super::eval::Context,
        predicate: Value,
        max_depth: usize,
        budget: &mut usize,
    ) -> Option<Self> {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;

        if eval.lisp_string(predicate).is_some() {
            return Some(Self::Regexp(predicate));
        }
        // `TreesitBuiltinPredicate` is checked before `lookup_thing_definition`
        // in `predicate_matches_node`, so `named` and `anonymous` never consult
        // `treesit-thing-settings` or invoke Lisp.
        if let Some(builtin) =
            TreesitBuiltinPredicate::from_symbol_value(predicate, eval.symbol_mode())
        {
            return Some(Self::Builtin(builtin));
        }
        if max_depth == 0 || !predicate.is_cons() {
            return None;
        }
        let head = predicate.cons_car();
        let boolean_predicate =
            TreesitBooleanPredicate::from_symbol_value(head, eval.symbol_mode())?;

        // Walk the argument cdr chain with the canonical GNU Brent cycle guard
        // (`GnuTailCycle`) and the shared node budget so circular or oversized
        // lists return `None` in bounded steps and fall through to
        // `validate_treesit_predicate` -> `(circular-list TAIL)`.
        let mut items = Vec::new();
        let mut tail = predicate.cons_cdr();
        let mut cycle = neovm_value::list_scan::GnuTailCycle::new(tail);
        while tail.is_cons() {
            items.push(Self::try_parse_inner(
                eval,
                tail.cons_car(),
                max_depth - 1,
                budget,
            )?);
            tail = tail.cons_cdr();
            if tail.is_cons() && cycle.check(tail).is_err() {
                return None;
            }
        }
        if !tail.is_nil() {
            return None;
        }
        match boolean_predicate {
            TreesitBooleanPredicate::Not => {
                if items.len() != 1 {
                    return None;
                }
                Some(Self::Not(Box::new(items.pop()?)))
            }
            TreesitBooleanPredicate::Or => {
                if items.is_empty() {
                    return None;
                }
                Some(Self::Or(items))
            }
            TreesitBooleanPredicate::And => {
                if items.is_empty() {
                    return None;
                }
                Some(Self::And(items))
            }
        }
    }

    /// Evaluate this pure predicate against `node` using only an immutable
    /// `&super::eval::Context` (compile-time guarantee against Lisp/GC calls).
    fn matches(
        &self,
        eval: &super::eval::Context,
        node: tree_sitter::Node<'_>,
        named_only: bool,
    ) -> Result<bool, Flow> {
        if named_only && !node.is_named() {
            return Ok(false);
        }
        match self {
            Self::Regexp(predicate) => {
                let Some(pattern) = eval.lisp_string(*predicate) else {
                    return Err(treesit_invalid_predicate(
                        "Unsupported tree-sitter predicate",
                        *predicate,
                    ));
                };
                neovm_text::emacs_core::regex::predicate_match(pattern, node.kind())
                    .map_err(|err| treesit_invalid_predicate(err.to_string(), *predicate))
            }
            Self::Builtin(builtin) => Ok(builtin.matches_node(node)),
            Self::Not(inner) => Ok(!inner.matches(eval, node, named_only)?),
            Self::Or(items) => {
                for item in items {
                    if item.matches(eval, node, named_only)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Self::And(items) => {
                for item in items {
                    if !item.matches(eval, node, named_only)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }
}

/// Typed sparse-tree walk driver unifying predicate mode, `process_fn`,
/// reversed child accumulator, and the active ancestor's `SpecpdlRootSlot` so
/// `(Pure, Some(slot))` and `(Rooted, None)` are unrepresentable at compile time.
enum SparseWalkDriver<'a> {
    /// Compiled pure-Rust predicate with nil `process_fn`: `PurePredicate::matches`
    /// takes `&Context` (cannot invoke Lisp or trigger GC), so zero `specpdl`
    /// root slots exist in this variant.
    Pure {
        predicate: &'a PurePredicate,
        out_rev: Value,
    },
    /// General predicate or non-nil `process_fn`: every active ancestor carries
    /// its own `SpecpdlRootSlot` by type, updated in O(1) on every push.
    Rooted {
        predicate: Value,
        process_fn: Value,
        out_rev: Value,
        out_slot: &'a super::eval::SpecpdlRootSlot,
    },
}

impl SparseWalkDriver<'_> {
    fn matches_node(
        &self,
        eval: &mut super::eval::Context,
        parser_id: u64,
        parser_value: Value,
        node: tree_sitter::Node<'_>,
        share: WalkShare,
    ) -> Result<bool, Flow> {
        match self {
            Self::Pure { predicate, .. } => predicate.matches(eval, node, false),
            Self::Rooted { predicate, .. } => predicate_matches_node(
                eval,
                parser_id,
                parser_value,
                node,
                *predicate,
                false,
                true,
                share,
            ),
        }
    }

    fn changed_by(&self) -> Value {
        match self {
            Self::Pure { .. } => Value::NIL,
            Self::Rooted {
                predicate,
                process_fn,
                ..
            } => {
                if process_fn.is_nil() {
                    *predicate
                } else {
                    *process_fn
                }
            }
        }
    }

    fn apply_process_fn(
        &self,
        eval: &mut super::eval::Context,
        parser_id: u64,
        node_value: Value,
        epoch: Option<u64>,
    ) -> Result<Value, Flow> {
        match self {
            Self::Pure { .. } => Ok(node_value),
            Self::Rooted { process_fn, .. } if process_fn.is_nil() => Ok(node_value),
            Self::Rooted { process_fn, .. } => {
                // `funcall_general` roots `process_fn` and `node_value` via
                // `SpecBinding::Backtrace1`; `node_value` is unused after the call.
                let value = eval.funcall_general(*process_fn, vec![node_value])?;
                let now = eval
                    .treesit
                    .parser(parser_id)
                    .map(|parser| parser.reparse_epoch());
                if now != epoch {
                    return Err(treesit_buffer_changed(*process_fn));
                }
                Ok(value)
            }
        }
    }

    /// Walk matching node's children using a child driver of the same variant,
    /// anchoring `payload` and the child accumulator in `specpdl` only for
    /// `Rooted` walks, and return `Value::cons(payload, children)`.
    fn walk_matching_children(
        &self,
        eval: &mut super::eval::Context,
        parser_id: u64,
        parser_value: Value,
        node: tree_sitter::Node<'_>,
        depth: i64,
        share: WalkShare,
        payload: Value,
    ) -> Result<Value, Flow> {
        let walk_children = |eval: &mut super::eval::Context,
                             child_driver: &mut SparseWalkDriver<'_>|
         -> Result<Value, Flow> {
            for idx in 0..node.child_count() {
                if let Some(child) = node.child(idx) {
                    build_sparse_tree(
                        eval,
                        parser_id,
                        parser_value,
                        child,
                        depth.saturating_sub(1),
                        share,
                        child_driver,
                    )?;
                }
            }
            Ok(Value::cons(payload, child_driver.take_reversed()))
        };

        match *self {
            Self::Pure { predicate, .. } => {
                #[cfg(test)]
                record_sparse_tree_peak_specpdl(eval);
                let mut child_driver = SparseWalkDriver::Pure {
                    predicate,
                    out_rev: Value::NIL,
                };
                walk_children(eval, &mut child_driver)
            }
            Self::Rooted {
                predicate,
                process_fn,
                ..
            } => {
                let root_scope = eval.save_specpdl_roots();
                if payload.is_heap_object() {
                    eval.push_specpdl_root(payload);
                }
                let my_slot = eval.push_specpdl_root_slot(Value::NIL);
                #[cfg(test)]
                record_sparse_tree_peak_specpdl(eval);
                let mut child_driver = SparseWalkDriver::Rooted {
                    predicate,
                    process_fn,
                    out_rev: Value::NIL,
                    out_slot: &my_slot,
                };
                let walk_res = walk_children(eval, &mut child_driver);
                eval.restore_specpdl_roots(root_scope);
                walk_res
            }
        }
    }

    fn push_entry(&mut self, eval: &mut super::eval::Context, entry: Value) {
        match self {
            Self::Pure { out_rev, .. } => {
                *out_rev = Value::cons(entry, *out_rev);
            }
            Self::Rooted {
                out_rev, out_slot, ..
            } => {
                *out_rev = Value::cons(entry, *out_rev);
                eval.set_specpdl_root_slot(out_slot, *out_rev);
            }
        }
    }

    fn take_reversed(&mut self) -> Value {
        let rev = match self {
            Self::Pure { out_rev, .. } | Self::Rooted { out_rev, .. } => {
                std::mem::replace(out_rev, Value::NIL)
            }
        };
        reverse_cons_list(rev)
    }
}

#[cfg(test)]
thread_local! {
    static SPARSE_TREE_PEAK_SPECPDL: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_sparse_tree_peak_specpdl(baseline: usize) {
    SPARSE_TREE_PEAK_SPECPDL.with(|peak| peak.set(baseline));
}

#[cfg(test)]
fn record_sparse_tree_peak_specpdl(eval: &super::eval::Context) {
    let current = eval.specpdl_len_for_test();
    SPARSE_TREE_PEAK_SPECPDL.with(|peak| peak.set(peak.get().max(current)));
}

#[cfg(test)]
fn sparse_tree_peak_specpdl() -> usize {
    SPARSE_TREE_PEAK_SPECPDL.with(std::cell::Cell::get)
}

fn reverse_cons_list(mut rev: Value) -> Value {
    let mut out = Value::NIL;
    while rev.is_cons() {
        out = Value::cons(rev.cons_car(), out);
        rev = rev.cons_cdr();
    }
    out
}

fn call_node_predicate(
    eval: &mut super::eval::Context,
    predicate: Value,
    parser_id: u64,
    node: tree_sitter::Node<'_>,
    guard: bool,
    share: WalkShare,
) -> Result<bool, Flow> {
    let raw = project_node_to_parser(eval, parser_id, node, share)
        .ok_or_else(|| treesit_buffer_changed(predicate))?;
    let epoch = eval
        .treesit
        .parser(parser_id)
        .map(|parser| parser.reparse_epoch());
    // SAFETY: `project_node_to_parser` returned a `TSNode` from `parser_id`'s live tree.
    let node_value = unsafe { make_node_value_from_raw(eval, parser_id, raw) };
    // `predicate` is already rooted by the entry builtin / composite
    // `predicate_matches_node` frame, and `funcall_general` roots both
    // `predicate` and `node_value` via `SpecBinding::Backtrace1` for the call.
    let result = eval.funcall_general(predicate, vec![node_value])?;
    // GNU `treesit_pred_with_guard` (`src/treesit.c:2232-2245`) signals when a
    // function predicate reparses. The timestamp advances only in
    // `treesit_ensure_parsed` after `ts_parser_parse`, so an edit that does
    // not reparse is allowed. A dotted `(string . function)` predicate is not
    // wrapped in that guard. This checks `reparse_epoch`, not `generation`:
    // `generation` also advances on every buffer edit.
    if guard {
        let now = eval
            .treesit
            .parser(parser_id)
            .map(|parser| parser.reparse_epoch());
        if now != epoch {
            return Err(treesit_buffer_changed(predicate));
        }
    }
    Ok(!result.is_nil())
}

/// Collect `or`/`and` predicate arguments using the canonical GNU Brent cycle
/// guard (`GnuTailCycle`, mirroring GNU `FOR_EACH_TAIL` without `CHECK_LIST_END`
/// at `src/treesit.c:4570, 4649, 4659`).
///
/// - Circular `cdr` chain -> signals `(circular-list TAIL)` with the tail datum.
/// - Non-cons terminating `cdr` -> stops cleanly without error, matching GNU.
fn collect_boolean_or_and_args(tail: Value) -> Result<Vec<Value>, Flow> {
    let mut items = Vec::new();
    let mut cur = tail;
    let mut cycle = neovm_value::list_scan::GnuTailCycle::new(cur);
    while cur.is_cons() {
        items.push(cur.cons_car());
        cur = cur.cons_cdr();
        if cur.is_cons() {
            cycle.check(cur)?;
        }
    }
    Ok(items)
}

/// Upfront whole-predicate validation mirroring GNU
/// `treesit_traverse_validate_predicate` (`src/treesit.c:4492-4587`).
///
/// Called once before traversal from `treesit-search-subtree`,
/// `treesit-search-forward`, `treesit-induce-sparse-tree`, and
/// `treesit-node-match-p` whenever `PurePredicate::try_parse` returns `None`,
/// so nested cycles or invalid shapes behind short-circuiting or
/// side-effecting `or`/`and` branches fail before any node is matched or
/// callback runs.
fn validate_treesit_predicate(
    eval: &super::eval::Context,
    language: Value,
    predicate: Value,
    recursion_level: usize,
) -> Result<(), Flow> {
    if recursion_level > 99 {
        return Err(treesit_invalid_predicate(
            "Predicate recursion level exceeded: it must not exceed 100 levels",
            predicate,
        ));
    }
    if eval.lisp_string(predicate).is_some() {
        return Ok(());
    }
    if TreesitBuiltinPredicate::from_symbol_value(predicate, eval.symbol_mode()).is_some() {
        return Ok(());
    }
    if let Some(definition) = lookup_thing_definition(eval, language, predicate) {
        return validate_treesit_predicate(eval, language, definition, recursion_level + 1);
    }
    if super::types::value_is_function(eval, predicate) {
        return Ok(());
    }
    if predicate.as_symbol_name(eval.symbol_mode()).is_some() {
        return Err(treesit_predicate_not_found(predicate));
    }
    if predicate.is_cons() {
        let head = predicate.cons_car();
        let tail = predicate.cons_cdr();
        if let Some(boolean_predicate) =
            TreesitBooleanPredicate::from_symbol_value(head, eval.symbol_mode())
        {
            return match boolean_predicate {
                TreesitBooleanPredicate::Not => {
                    if !tail.is_cons() {
                        return Err(treesit_invalid_predicate(
                            "Invalid `not' predicate",
                            predicate,
                        ));
                    }
                    // GNU `src/treesit.c:4546`: `Flength (cdr)` -> `list_length`:
                    // signals `(circular-list TAIL)` on cycles and
                    // `(wrong-type-argument listp <non-nil-cdr>)` on improper tails.
                    let len = neovm_value::list_scan::proper_list_length_or_signal(tail)?;
                    if len != 1 {
                        return Err(treesit_invalid_predicate(
                            "`not' can only have one argument",
                            predicate,
                        ));
                    }
                    validate_treesit_predicate(eval, language, tail.cons_car(), recursion_level + 1)
                }
                TreesitBooleanPredicate::Or | TreesitBooleanPredicate::And => {
                    if !tail.is_cons() {
                        return Err(treesit_invalid_predicate(
                            "`or' or `and' must have a list of patterns as arguments ",
                            predicate,
                        ));
                    }
                    // GNU `src/treesit.c:4570`: `FOR_EACH_TAIL (cdr)` without
                    // `CHECK_LIST_END`: signals `(circular-list TAIL)` on cycles
                    // and stops cleanly at a non-cons terminator.
                    let mut cur = tail;
                    let mut cycle = neovm_value::list_scan::GnuTailCycle::new(cur);
                    while cur.is_cons() {
                        validate_treesit_predicate(
                            eval,
                            language,
                            cur.cons_car(),
                            recursion_level + 1,
                        )?;
                        cur = cur.cons_cdr();
                        if cur.is_cons() {
                            cycle.check(cur)?;
                        }
                    }
                    Ok(())
                }
            };
        }
        if eval.lisp_string(head).is_some() && super::types::value_is_function(eval, tail) {
            return Ok(());
        }
    }
    Err(treesit_invalid_predicate(
        "Invalid predicate, see `treesit-thing-settings' for valid forms of predicate",
        predicate,
    ))
}

/// Validate `predicate` up front, returning `Ok(false)` when
/// `treesit-predicate-not-found` should be ignored (matching GNU
/// `src/treesit.c:4826-4835, 4901-4910, 5041-5050, 5098-5109`).
fn validate_predicate_or_ignore_missing(
    eval: &super::eval::Context,
    parser_value: Value,
    predicate: Value,
    ignore_missing: bool,
) -> Result<bool, Flow> {
    let language = parser_record_slot(parser_value, PARSER_SLOT_LANGUAGE)?;
    match validate_treesit_predicate(eval, language, predicate, 0).kinded() {
        Ok(()) => Ok(true),
        Err(FlowKind::Signal(sig))
            if ignore_missing && sig.symbol == intern("treesit-predicate-not-found") =>
        {
            Ok(false)
        }
        Err(err) => Err(Flow::from_kind(err)),
    }
}

fn predicate_matches_node(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_value: Value,
    node: tree_sitter::Node<'_>,
    predicate: Value,
    named_only: bool,
    ignore_missing: bool,
    share: WalkShare,
) -> Result<bool, Flow> {
    if named_only && !node.is_named() {
        return Ok(false);
    }

    if let Some(pattern) = eval.lisp_string(predicate) {
        return neovm_text::emacs_core::regex::predicate_match(pattern, node.kind())
            .map_err(|err| treesit_invalid_predicate(err.to_string(), predicate));
    }

    if let Some(builtin) = TreesitBuiltinPredicate::from_symbol_value(predicate, eval.symbol_mode())
    {
        return Ok(builtin.matches_node(node));
    }

    if let Some(definition) = lookup_thing_definition(
        eval,
        parser_record_slot(parser_value, PARSER_SLOT_LANGUAGE)?,
        predicate,
    ) {
        // Pure-Rust thing definitions evaluate via `&Context` (compile-time
        // impossible to call Lisp or GC), skipping per-node specpdl roots.
        if let Some(pure) = PurePredicate::try_parse(eval, definition) {
            return pure.matches(eval, node, named_only);
        }
        let root_scope = eval.save_specpdl_roots();
        if definition.is_heap_object() {
            eval.push_specpdl_root(definition);
        }
        let matched = predicate_matches_node(
            eval,
            parser_id,
            parser_value,
            node,
            definition,
            named_only,
            ignore_missing,
            share,
        );
        eval.restore_specpdl_roots(root_scope);
        return matched;
    }

    if predicate.as_symbol_name(eval.symbol_mode()).is_some()
        && !predicate_function_p(eval, predicate)
    {
        return if ignore_missing {
            Ok(false)
        } else {
            Err(treesit_predicate_not_found(predicate))
        };
    }

    if predicate_function_p(eval, predicate) && !predicate.is_cons() {
        return call_node_predicate(eval, predicate, parser_id, node, true, share);
    }

    if !predicate.is_cons() {
        return Err(treesit_invalid_predicate(
            "Unsupported tree-sitter predicate",
            predicate,
        ));
    }

    let head = predicate.cons_car();
    let tail = predicate.cons_cdr();
    if let Some(boolean_predicate) =
        TreesitBooleanPredicate::from_symbol_value(head, eval.symbol_mode())
    {
        // Pure-Rust boolean predicates evaluate via `&Context` without
        // touching `specpdl`. Cyclic, malformed, or Lisp-calling forms return
        // `None` from `PurePredicate::try_parse` and fall through below.
        if let Some(pure) = PurePredicate::try_parse(eval, predicate) {
            return pure.matches(eval, node, named_only);
        }
        return match boolean_predicate {
            TreesitBooleanPredicate::Not => {
                if !tail.is_cons() {
                    return Err(treesit_invalid_predicate(
                        "Invalid `not' predicate",
                        predicate,
                    ));
                }
                let args = neovm_value::list_scan::collect_proper_list_items(tail)?;
                if args.len() != 1 {
                    return Err(treesit_invalid_predicate(
                        "`not' can only have one argument",
                        predicate,
                    ));
                }
                let root_scope = eval.save_specpdl_roots();
                if args[0].is_heap_object() {
                    eval.push_specpdl_root(args[0]);
                }
                let matched = predicate_matches_node(
                    eval,
                    parser_id,
                    parser_value,
                    node,
                    args[0],
                    named_only,
                    ignore_missing,
                    share,
                );
                eval.restore_specpdl_roots(root_scope);
                Ok(!matched?)
            }
            TreesitBooleanPredicate::Or | TreesitBooleanPredicate::And => {
                if !tail.is_cons() {
                    return Err(treesit_invalid_predicate(
                        "`or' or `and' must have a list of patterns as arguments ",
                        predicate,
                    ));
                }
                let args = collect_boolean_or_and_args(tail)?;
                if args.is_empty() {
                    return Err(treesit_invalid_predicate(
                        "`or' or `and' must have a list of patterns as arguments ",
                        predicate,
                    ));
                }
                let root_scope = eval.save_specpdl_roots();
                for &item in &args {
                    if item.is_heap_object() {
                        eval.push_specpdl_root(item);
                    }
                }
                let outcome = (|| -> Result<bool, Flow> {
                    match boolean_predicate {
                        TreesitBooleanPredicate::Or => {
                            for item in args {
                                if predicate_matches_node(
                                    eval,
                                    parser_id,
                                    parser_value,
                                    node,
                                    item,
                                    named_only,
                                    ignore_missing,
                                    share,
                                )? {
                                    return Ok(true);
                                }
                            }
                            Ok(false)
                        }
                        TreesitBooleanPredicate::And => {
                            for item in args {
                                if !predicate_matches_node(
                                    eval,
                                    parser_id,
                                    parser_value,
                                    node,
                                    item,
                                    named_only,
                                    ignore_missing,
                                    share,
                                )? {
                                    return Ok(false);
                                }
                            }
                            Ok(true)
                        }
                        TreesitBooleanPredicate::Not => unreachable!(),
                    }
                })();
                eval.restore_specpdl_roots(root_scope);
                outcome
            }
        };
    }

    if let Some(pattern) = eval.lisp_string(head) {
        if !predicate_function_p(eval, tail) {
            return Err(treesit_invalid_predicate(
                "Dotted tree-sitter predicates expect a callable cdr",
                predicate,
            ));
        }
        if !neovm_text::emacs_core::regex::predicate_match(pattern, node.kind())
            .map_err(|err| treesit_invalid_predicate(err.to_string(), predicate))?
        {
            return Ok(false);
        }
        // GNU calls this dotted predicate with `calln` and no
        // `treesit_pred_with_guard` (`src/treesit.c:4667-4683`). A reparse
        // inside it frees the tree GNU is still walking; that is UB and not a
        // contract. Neomacs walks a clone. If this predicate returns t, the
        // result sites path-remap the clone node onto the live tree, which
        // can have a different type than the regexp matched.
        return call_node_predicate(eval, tail, parser_id, node, false, share);
    }

    Err(treesit_invalid_predicate(
        "Malformed tree-sitter predicate",
        predicate,
    ))
}

fn first_child_for_search(
    node: tree_sitter::Node<'_>,
    forward: bool,
    named_only: bool,
) -> Option<tree_sitter::Node<'_>> {
    if named_only {
        let count = node.named_child_count();
        if count == 0 {
            None
        } else if forward {
            node.named_child(0)
        } else {
            node.named_child((count - 1) as u32)
        }
    } else {
        let count = node.child_count();
        if count == 0 {
            None
        } else if forward {
            node.child(0)
        } else {
            node.child(count - 1)
        }
    }
}

fn sibling_for_search(
    node: tree_sitter::Node<'_>,
    forward: bool,
    named_only: bool,
) -> Option<tree_sitter::Node<'_>> {
    match (forward, named_only) {
        (true, true) => node.next_named_sibling(),
        (true, false) => node.next_sibling(),
        (false, true) => node.prev_named_sibling(),
        (false, false) => node.prev_sibling(),
    }
}

fn descend_to_leaf(mut node: tree_sitter::Node<'_>, forward: bool) -> tree_sitter::Node<'_> {
    while let Some(child) = first_child_for_search(node, forward, false) {
        node = child;
    }
    node
}

#[allow(clippy::too_many_arguments)] // tree-sitter traversal state is explicit and allocation-free
fn search_subtree_impl<'tree>(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_value: Value,
    node: tree_sitter::Node<'tree>,
    predicate: Value,
    forward: bool,
    named_only: bool,
    depth: i64,
    skip_root: bool,
    share: WalkShare,
) -> Result<Option<tree_sitter::Node<'tree>>, Flow> {
    if !skip_root
        && predicate_matches_node(
            eval,
            parser_id,
            parser_value,
            node,
            predicate,
            named_only,
            false,
            share,
        )?
    {
        return Ok(Some(node));
    }
    if depth == 0 {
        return Ok(None);
    }
    let Some(mut child) = first_child_for_search(node, forward, named_only) else {
        return Ok(None);
    };
    loop {
        if let Some(found) = search_subtree_impl(
            eval,
            parser_id,
            parser_value,
            child,
            predicate,
            forward,
            named_only,
            depth - 1,
            false,
            share,
        )? {
            return Ok(Some(found));
        }
        let Some(next) = sibling_for_search(child, forward, false) else {
            break;
        };
        child = next;
    }
    Ok(None)
}

fn search_forward_impl<'tree>(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_value: Value,
    start: tree_sitter::Node<'tree>,
    predicate: Value,
    forward: bool,
    named_only: bool,
    share: WalkShare,
) -> Result<Option<tree_sitter::Node<'tree>>, Flow> {
    let mut current = start;
    loop {
        if let Some(sibling) = sibling_for_search(current, forward, named_only) {
            let candidate = descend_to_leaf(sibling, forward);
            if predicate_matches_node(
                eval,
                parser_id,
                parser_value,
                candidate,
                predicate,
                named_only,
                false,
                share,
            )? {
                return Ok(Some(candidate));
            }
            current = candidate;
        }
        if sibling_for_search(current, forward, named_only).is_some() {
            continue;
        }
        let Some(parent) = current.parent() else {
            return Ok(None);
        };
        current = parent;
        if predicate_matches_node(
            eval,
            parser_id,
            parser_value,
            current,
            predicate,
            named_only,
            false,
            share,
        )? {
            return Ok(Some(current));
        }
    }
}

fn subtree_stats(node: tree_sitter::Node<'_>) -> (i64, i64, i64) {
    let child_count = node.child_count() as i64;
    let mut max_depth = 1;
    let mut max_width = child_count;
    let mut count = 1;
    for idx in 0..node.child_count() {
        if let Some(child) = node.child(idx) {
            let (child_depth, child_width, child_count) = subtree_stats(child);
            max_depth = max_depth.max(child_depth + 1);
            max_width = max_width.max(child_width);
            count += child_count;
        }
    }
    (max_depth, max_width, count)
}

fn build_sparse_tree(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_value: Value,
    node: tree_sitter::Node<'_>,
    depth: i64,
    share: WalkShare,
    driver: &mut SparseWalkDriver<'_>,
) -> Result<(), Flow> {
    // GNU `treesit_build_sparse_tree` (`src/treesit.c:4937-4975`) omits a
    // node that does not match and attaches its matches to the nearest
    // matching ancestor. `process_fn` runs before the children
    // (`src/treesit.c:4941-4950`).
    //
    // Matches are prepended onto the active ancestor's `SparseWalkDriver`:
    // - `SparseWalkDriver::Pure`: evaluates via `PurePredicate::matches(&Context)`
    //   with no `process_fn` and no `SpecpdlRootSlot`, touching zero `specpdl` slots.
    // - `SparseWalkDriver::Rooted`: uses at most 2 `specpdl` slots per matching
    //   internal ancestor on the active recursion spine (`<= 2 * D_m` in
    //   `build_sparse_tree`, `<= 5 + 2 * D_m` including entry roots, where
    //   `D_m <= min(max(depth, 0), tree_height - 1)`), updating its typed
    //   `out_slot` in O(1) on every `push_entry`.
    #[cfg(test)]
    record_sparse_tree_peak_specpdl(eval);
    let matched = driver.matches_node(eval, parser_id, parser_value, node, share)?;

    if !matched {
        // GNU visits children only when `limit > 0` (`src/treesit.c:4957`).
        // Zero and negative DEPTH match this node and do not walk downward.
        if depth > 0 {
            for idx in 0..node.child_count() {
                if let Some(child) = node.child(idx) {
                    build_sparse_tree(
                        eval,
                        parser_id,
                        parser_value,
                        child,
                        depth.saturating_sub(1),
                        share,
                        driver,
                    )?;
                }
            }
        }
        return Ok(());
    }

    let raw = project_node_to_parser(eval, parser_id, node, share)
        .ok_or_else(|| treesit_buffer_changed(driver.changed_by()))?;
    let epoch = eval
        .treesit
        .parser(parser_id)
        .map(|parser| parser.reparse_epoch());
    // SAFETY: `project_node_to_parser` returned a `TSNode` from `parser_id`'s live tree.
    let node_value = unsafe { make_node_value_from_raw(eval, parser_id, raw) };
    let payload = driver.apply_process_fn(eval, parser_id, node_value, epoch)?;

    let entry = if depth > 0 && node.child_count() > 0 {
        driver.walk_matching_children(eval, parser_id, parser_value, node, depth, share, payload)?
    } else {
        Value::cons(payload, Value::NIL)
    };

    driver.push_entry(eval, entry);
    Ok(())
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_available_p(args: Vec<Value>) -> EvalResult {
    builtin_treesit_available_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_available_p_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-available-p", &args, 0)?;
    Ok(Value::T)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_compiled_query_p(args: Vec<Value>) -> EvalResult {
    builtin_treesit_compiled_query_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_compiled_query_p_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-compiled-query-p", &args, 1)?;
    Ok(if runtime::is_compiled_query(args[0]) {
        Value::T
    } else {
        Value::NIL
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_induce_sparse_tree(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_induce_sparse_tree_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_induce_sparse_tree_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-induce-sparse-tree", &args, 2, 4)?;
    let depth = match args.get(3).copied().unwrap_or(Value::NIL) {
        value if value.is_nil() => 1000,
        value => expect_fixnum(&value)?,
    };
    let handle = ensure_current_node(eval, "treesit-induce-sparse-tree", args[0])?;
    let parser_value = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?
        .value();
    let process_fn = args.get(2).copied().unwrap_or(Value::NIL);
    let parsed_pure = PurePredicate::try_parse(eval, args[1]);
    if parsed_pure.is_none()
        && !validate_predicate_or_ignore_missing(eval, parser_value, args[1], true)?
    {
        return Ok(Value::NIL);
    }
    let pure_pred = if process_fn.is_nil() {
        parsed_pure
    } else {
        None
    };
    let mut share = walk_share(eval, handle.parser_id);
    let walk = parser_tree_clone(eval, handle.parser_id, args[0])?;
    // SAFETY: every `NodeEntry.raw` names the parser's current tree
    // (`insert_node` enforces it and `apply_parser_edits` retargets it), and
    // `walk` was just cloned from that live tree.
    let root = unsafe { node_on_clone(eval, handle.parser_id, &walk, handle.raw, &mut share) };
    let finalize_walk = |eval: &mut super::eval::Context,
                         driver: &mut SparseWalkDriver<'_>|
     -> EvalResult {
        match build_sparse_tree(
            eval,
            handle.parser_id,
            parser_value,
            root,
            depth,
            share,
            driver,
        )
        .kinded()
        {
            Ok(()) => {
                let matches = driver.take_reversed();
                if matches.is_nil() {
                    Ok(Value::NIL)
                } else {
                    // GNU returns the dummy parent `(nil . matches)` (`treesit.c:5051-5069`).
                    // Its car is nil when the start node does not match. When the start
                    // node matches, it is the single element of that list.
                    Ok(Value::cons(Value::NIL, matches))
                }
            }
            Err(FlowKind::Signal(sig)) if sig.symbol == intern("treesit-predicate-not-found") => {
                Ok(Value::NIL)
            }
            Err(err) => Err(Flow::from_kind(err)),
        }
    };

    match pure_pred.as_ref() {
        Some(pure) => {
            let mut driver = SparseWalkDriver::Pure {
                predicate: pure,
                out_rev: Value::NIL,
            };
            finalize_walk(eval, &mut driver)
        }
        None => {
            let scope = eval.save_specpdl_roots();
            for value in [args[0], args[1], process_fn, parser_value] {
                if value.is_heap_object() {
                    eval.push_specpdl_root(value);
                }
            }
            let top_slot = eval.push_specpdl_root_slot(Value::NIL);
            let mut driver = SparseWalkDriver::Rooted {
                predicate: args[1],
                process_fn,
                out_rev: Value::NIL,
                out_slot: &top_slot,
            };
            let outcome = finalize_walk(eval, &mut driver);
            eval.restore_specpdl_roots(scope);
            outcome
        }
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_language_abi_version(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_language_abi_version_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_language_abi_version_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-language-abi-version", &args, 0, 1)?;
    let Some(language_arg) = args.first() else {
        return Ok(Value::NIL);
    };
    if language_arg.is_nil() {
        return Ok(Value::NIL);
    }
    let language = parse_symbol_arg(
        "treesit-language-abi-version",
        language_arg,
        eval.symbol_mode(),
    )?;
    match load_language(eval, language) {
        Ok((loaded, _)) => Ok(Value::fixnum(loaded.abi_version() as i64)),
        Err(_) => Ok(Value::NIL),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_language_available_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_language_available_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_language_available_p_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-language-available-p", &args, 1, 2)?;
    let language = parse_symbol_arg("treesit-language-available-p", &args[0], eval.symbol_mode())?;
    let detail = args.get(1).is_some_and(|value| !value.is_nil());
    match load_language(eval, language) {
        Ok(_) if detail => Ok(Value::cons(Value::T, Value::NIL)),
        Ok(_) => Ok(Value::T),
        Err(data) if detail => Ok(Value::cons(Value::NIL, data)),
        Err(_) => Ok(Value::NIL),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_library_abi_version(args: Vec<Value>) -> EvalResult {
    builtin_treesit_library_abi_version_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_library_abi_version_slice(args: &[Value]) -> EvalResult {
    expect_args_range("treesit-library-abi-version", &args, 0, 1)?;
    if args.first().is_some_and(|value| !value.is_nil()) {
        Ok(Value::fixnum(MIN_COMPATIBLE_LANGUAGE_VERSION as i64))
    } else {
        Ok(Value::fixnum(LANGUAGE_VERSION as i64))
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_check(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_check_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_check_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-check", &args, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let property_name = args[1].as_symbol_name(eval.symbol_mode()).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::symbol("symbolp"),
                args[1],
                Value::symbol("treesit-node-check"),
            ],
        )
    })?;
    let Some(property) = TreesitNodeProperty::from_symbol_name(property_name) else {
        return Err(signal(
            "error",
            vec![
                Value::string(
                    "Expecting `named', `missing', `extra', `outdated', `has-error', or `live'",
                ),
                args[1],
            ],
        ));
    };

    if property == TreesitNodeProperty::Outdated {
        // GNU compares the node's creation timestamp before checking raw-node
        // freshness. Reparse can already have purged the corresponding TSNode.
        // Neomacs safety invalidation can also retire raw nodes before reparse;
        // a current node stays non-outdated while ordinary node access signals.
        let metadata = runtime::node_metadata(args[0])
            .ok_or_else(|| node_type_error("treesit-node-check", args[0]))?;
        let parser_id =
            runtime::parser_id(metadata.parser()).ok_or_else(|| node_outdated_error(args[0]))?;
        let parser = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| node_outdated_error(args[0]))?;
        return Ok(if parser.reparse_epoch() == metadata.reparse_epoch() {
            Value::NIL
        } else {
            Value::T
        });
    }

    let handle = expect_node_handle(eval, "treesit-node-check", args[0])?;
    let node = ensure_current_node(eval, "treesit-node-check", args[0])?;
    let ts_node = unsafe { tree_sitter::Node::from_raw(node.raw) };
    let result = match property {
        TreesitNodeProperty::Named => ts_node.is_named(),
        TreesitNodeProperty::Missing => ts_node.is_missing(),
        TreesitNodeProperty::Extra => ts_node.is_extra(),
        TreesitNodeProperty::HasError => ts_node.has_error(),
        TreesitNodeProperty::Live => parser_live_p(eval, handle.parser_id),
        TreesitNodeProperty::Outdated => unreachable!(),
    };
    Ok(if result { Value::T } else { Value::NIL })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_child(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_child_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_child_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-child", &args, 2, 3)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-child", args[0])?;
    let mut idx = expect_int(&args[1])?;
    let named = args.get(2).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let count = if named {
        node.named_child_count() as i64
    } else {
        node.child_count() as i64
    };
    if idx < 0 {
        idx += count;
    }
    if idx < 0 {
        return Ok(Value::NIL);
    }
    let idx =
        u32::try_from(idx).map_err(|_| signal(LispCondition::ArgsOutOfRange, vec![args[1]]))?;
    let child = if named {
        node.named_child(idx)
    } else {
        node.child(idx)
    };
    Ok(child.map_or(Value::NIL, |child| {
        make_node_value_for_parser(eval, handle.parser_id, child)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_child_by_field_name(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_child_by_field_name_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_child_by_field_name_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-child-by-field-name", &args, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-child-by-field-name", args[0])?;
    let field_name = expect_string_lossy(&args[1])?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(node
        .child_by_field_name(&field_name)
        .map_or(Value::NIL, |child| {
            make_node_value_for_parser(eval, handle.parser_id, child)
        }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_child_count(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_child_count_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_child_count_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-child-count", &args, 1, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-child-count", args[0])?;
    let named = args.get(1).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(Value::fixnum(if named {
        node.named_child_count() as i64
    } else {
        node.child_count() as i64
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_descendant_for_range(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_descendant_for_range_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_descendant_for_range_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-descendant-for-range", &args, 3, 4)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-descendant-for-range", args[0])?;
    let parser = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?;
    let buf = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| node_buffer_killed_error(args[0]))?;
    let start_byte = treesit_position_to_relative_byte(buf, args[1])?;
    let end_byte = treesit_position_to_relative_byte(buf, args[2])?;
    let named = args.get(3).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let descendant = if named {
        node.named_descendant_for_byte_range(start_byte, end_byte)
    } else {
        node.descendant_for_byte_range(start_byte, end_byte)
    };
    Ok(descendant.map_or(Value::NIL, |child| {
        make_node_value_for_parser(eval, handle.parser_id, child)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_end(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_end_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_end_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-end", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-end", args[0])?;
    let parser = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?;
    let buf = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| node_buffer_killed_error(args[0]))?;
    let visible_start = parser_visible_start(parser).ok_or_else(|| node_outdated_error(args[0]))?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(byte_offset_to_lisp_pos(buf, visible_start, node.end_byte()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_eq(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_eq_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_eq_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-eq", &args, 2)?;
    if args[0].is_nil() || args[1].is_nil() {
        return Ok(Value::NIL);
    }
    let left = ensure_current_node(eval, "treesit-node-eq", args[0])?;
    let right = ensure_current_node(eval, "treesit-node-eq", args[1])?;
    let equal = left.parser_id == right.parser_id
        && left.reparse_epoch == right.reparse_epoch
        && unsafe {
            tree_sitter::Node::from_raw(left.raw) == tree_sitter::Node::from_raw(right.raw)
        };
    Ok(if equal { Value::T } else { Value::NIL })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_field_name_for_child(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_field_name_for_child_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_field_name_for_child_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-field-name-for-child", &args, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-field-name-for-child", args[0])?;
    let mut idx = expect_int(&args[1])?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let count = node.child_count() as i64;
    if idx < 0 {
        idx += count;
    }
    if idx < 0 {
        return Ok(Value::NIL);
    }
    let idx =
        u32::try_from(idx).map_err(|_| signal(LispCondition::ArgsOutOfRange, vec![args[1]]))?;
    Ok(node
        .field_name_for_child(idx)
        .map_or(Value::NIL, Value::string))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_first_child_for_pos(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_first_child_for_pos_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_first_child_for_pos_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-first-child-for-pos", &args, 2, 3)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-first-child-for-pos", args[0])?;
    let parser = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?;
    let buf = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| node_buffer_killed_error(args[0]))?;
    let byte = treesit_position_to_relative_byte(buf, args[1])?;
    let named = args.get(2).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let child = if named {
        node.first_named_child_for_byte(byte)
    } else {
        node.first_child_for_byte(byte)
    };
    Ok(child.map_or(Value::NIL, |child| {
        make_node_value_for_parser(eval, handle.parser_id, child)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_match_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_match_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_match_p_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-match-p", &args, 2, 3)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let ignore_missing = args.get(2).is_some_and(|value| !value.is_nil());
    let handle = ensure_current_node(eval, "treesit-node-match-p", args[0])?;
    let parser_value = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?
        .value();
    if PurePredicate::try_parse(eval, args[1]).is_none()
        && !validate_predicate_or_ignore_missing(eval, parser_value, args[1], ignore_missing)?
    {
        return Ok(Value::NIL);
    }
    let mut share = walk_share(eval, handle.parser_id);
    let walk = parser_tree_clone(eval, handle.parser_id, args[0])?;
    // SAFETY: every `NodeEntry.raw` names the parser's current tree
    // (`insert_node` enforces it and `apply_parser_edits` retargets it), and
    // `walk` was just cloned from that live tree.
    let node = unsafe { node_on_clone(eval, handle.parser_id, &walk, handle.raw, &mut share) };
    let root_scope = eval.save_specpdl_roots();
    for value in [args[0], args[1], parser_value] {
        if value.is_heap_object() {
            eval.push_specpdl_root(value);
        }
    }
    let matched = predicate_matches_node(
        eval,
        handle.parser_id,
        parser_value,
        node,
        args[1],
        false,
        ignore_missing,
        share,
    );
    eval.restore_specpdl_roots(root_scope);
    Ok(if matched? { Value::T } else { Value::NIL })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_next_sibling(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_next_sibling_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_next_sibling_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-next-sibling", &args, 1, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-next-sibling", args[0])?;
    let named = args.get(1).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let sibling = if named {
        node.next_named_sibling()
    } else {
        node.next_sibling()
    };
    Ok(sibling.map_or(Value::NIL, |sibling| {
        make_node_value_for_parser(eval, handle.parser_id, sibling)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_p(args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_p_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-node-p", &args, 1)?;
    Ok(if runtime::is_node(args[0]) {
        Value::T
    } else {
        Value::NIL
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_parent(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_parent_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_parent_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-parent", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-parent", args[0])?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(node.parent().map_or(Value::NIL, |parent| {
        make_node_value_for_parser(eval, handle.parser_id, parent)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_parser(args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_parser_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_parser_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-node-parser", &args, 1)?;
    let Some(node) = args[0].as_treesit_node_data() else {
        return Err(node_type_error("treesit-node-parser", args[0]));
    };
    Ok(node.get(NODE_SLOT_PARSER).unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_prev_sibling(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_prev_sibling_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_prev_sibling_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-node-prev-sibling", &args, 1, 2)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-prev-sibling", args[0])?;
    let named = args.get(1).is_some_and(|value| !value.is_nil());
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    let sibling = if named {
        node.prev_named_sibling()
    } else {
        node.prev_sibling()
    };
    Ok(sibling.map_or(Value::NIL, |sibling| {
        make_node_value_for_parser(eval, handle.parser_id, sibling)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_start(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_start_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_start_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-start", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-start", args[0])?;
    let parser = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?;
    let buf = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| node_buffer_killed_error(args[0]))?;
    let visible_start = parser_visible_start(parser).ok_or_else(|| node_outdated_error(args[0]))?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(byte_offset_to_lisp_pos(
        buf,
        visible_start,
        node.start_byte(),
    ))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_string(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_node_string_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_string_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-string", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-string", args[0])?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(Value::string(node.to_sexp()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_node_type(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_node_type_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_node_type_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-node-type", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let handle = ensure_current_node(eval, "treesit-node-type", args[0])?;
    let node = unsafe { tree_sitter::Node::from_raw(handle.raw) };
    Ok(Value::string(node.kind()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_add_notifier(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_add_notifier_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_add_notifier_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-add-notifier", &args, 2)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-add-notifier", args[0])?;
    if args[1].as_symbol_name(eval.symbol_mode()).is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[1]],
        ));
    }
    let mut items =
        neovm_value::value::list_to_vec(&parser_record_slot(args[0], PARSER_SLOT_NOTIFIERS)?)
            .unwrap_or_default();
    if !items.contains(&args[1]) {
        items.insert(0, args[1]);
        if !args[0].set_record_slot(PARSER_SLOT_NOTIFIERS, Value::list(items)) {
            return Err(signal(
                "error",
                vec![Value::string("Failed to update parser notifiers")],
            ));
        }
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_buffer(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_buffer_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_buffer_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-buffer", &args, 1)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-buffer", args[0])?;
    let parser = eval
        .treesit
        .parser(parser_id)
        .ok_or_else(|| parser_deleted_error(args[0]))?;
    Ok(Value::make_buffer(parser.orig_buffer_id()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_create(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_create_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_create_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-parser-create", &args, 1, 4)?;
    let language = parse_symbol_arg("treesit-parser-create", &args[0], eval.symbol_mode())?;
    let tag = expect_symbol_or_nil(
        "treesit-parser-create",
        args.get(3).copied().unwrap_or(Value::NIL),
        eval.symbol_mode(),
    )?;
    if tag.is_t() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::list(vec![Value::symbol("not"), Value::T]), Value::T],
        ));
    }

    let (orig_buffer_id, root_buffer_id, buffer_value) = resolve_buffer_ids(eval, args.get(1))?;
    // GNU `Ftreesit_parser_create` (`src/treesit.c:2387-2388`) resolves and
    // validates `treesit-language-remap-alist` before checking parser reuse.
    let remapped_language = resolve_parser_language_symbol(eval, args[0])?;
    if args.get(2).is_none_or(|value| value.is_nil())
        && let Some(existing) = eval
            .treesit
            .find_reusable_parser(orig_buffer_id, language, tag)
    {
        return Ok(existing);
    }

    let (loaded_language, _) = load_language(eval, remapped_language)
        .map_err(|detail| signal_with_data("treesit-load-language-error", detail))?;
    let mut parser = Parser::new();
    parser
        .set_language(&loaded_language)
        .map_err(|err| signal("error", vec![Value::string(format!("ABI mismatch: {err}"))]))?;

    let tracking_linecol = eval.treesit.linecol_cache(orig_buffer_id).is_some()
        || language_requires_linecol_tracking(eval, remapped_language);
    if tracking_linecol {
        eval.treesit.enable_linecol_tracking(orig_buffer_id);
    }
    let placeholder = Value::NIL;
    let id = eval.treesit.insert_parser(
        placeholder,
        orig_buffer_id,
        root_buffer_id,
        language,
        tag,
        parser,
        tracking_linecol,
    );
    let value = runtime::make_parser_value(id, Value::symbol(language), buffer_value, tag);
    let entry = eval.treesit.parser_mut(id).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Failed to register tree-sitter parser")],
        )
    })?;
    entry.set_value(value);
    Ok(value)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_delete(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_delete_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_delete_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-delete", &args, 1)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-delete", args[0])?;
    let (need_to_gc_buffer, buffer_id) = {
        let parser = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| parser_deleted_error(args[0]))?;
        (parser.need_to_gc_buffer(), parser.orig_buffer_id())
    };
    let _ = eval.treesit.mark_parser_deleted(parser_id);
    if need_to_gc_buffer {
        let _ = eval.edit.buffers.kill_buffer(buffer_id);
        eval.forget_buffer_redisplay_revisions(&[buffer_id]);
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_included_ranges(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_included_ranges_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_included_ranges_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-included-ranges", &args, 1)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-included-ranges", args[0])?;
    parser_record_slot(args[0], runtime::PARSER_SLOT_INCLUDED_RANGES)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_language(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_language_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_language_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-language", &args, 1)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-language", args[0])?;
    parser_record_slot(args[0], PARSER_SLOT_LANGUAGE)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_list(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_list_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_list_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-parser-list", &args, 0, 3)?;
    let (orig_buffer_id, root_buffer_id, _) = resolve_buffer_ids(eval, args.first())?;
    let language = match args.get(1).copied().unwrap_or(Value::NIL) {
        value if value.is_nil() => None,
        value => Some(parse_symbol_arg(
            "treesit-parser-list",
            &value,
            eval.symbol_mode(),
        )?),
    };
    let tag = args.get(2).copied().unwrap_or(Value::NIL);
    let tag_filter = if tag.is_t() {
        ParserTagFilter::Any
    } else {
        expect_symbol_or_nil("treesit-parser-list", tag, eval.symbol_mode())?;
        ParserTagFilter::Exact(tag)
    };
    let items =
        eval.treesit
            .parser_values_for(root_buffer_id, orig_buffer_id, language, tag_filter);
    Ok(Value::list(items))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_notifiers(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_notifiers_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_notifiers_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-notifiers", &args, 1)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-notifiers", args[0])?;
    parser_record_slot(args[0], PARSER_SLOT_NOTIFIERS)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_p(args: Vec<Value>) -> EvalResult {
    builtin_treesit_parser_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_p_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-parser-p", &args, 1)?;
    Ok(if runtime::is_parser(args[0]) {
        Value::T
    } else {
        Value::NIL
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_remove_notifier(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_remove_notifier_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_remove_notifier_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-remove-notifier", &args, 2)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-remove-notifier", args[0])?;
    if args[1].as_symbol_name(eval.symbol_mode()).is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[1]],
        ));
    }
    let items =
        neovm_value::value::list_to_vec(&parser_record_slot(args[0], PARSER_SLOT_NOTIFIERS)?)
            .unwrap_or_default()
            .into_iter()
            .filter(|item| *item != args[1])
            .collect::<Vec<_>>();
    if !args[0].set_record_slot(PARSER_SLOT_NOTIFIERS, Value::list(items)) {
        return Err(signal(
            "error",
            vec![Value::string("Failed to update parser notifiers")],
        ));
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_root_node(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_root_node_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_root_node_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-root-node", &args, 1)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-root-node", args[0])?;
    ensure_parser_parsed(eval, parser_id)?;
    let root = {
        let parser = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| parser_deleted_error(args[0]))?;
        parser
            .root_raw()
            .ok_or_else(|| treesit_parse_error(args[0]))?
    };
    Ok(make_node_value_for_parser(eval, parser_id, unsafe {
        tree_sitter::Node::from_raw(root)
    }))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_set_included_ranges(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_set_included_ranges_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_set_included_ranges_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-set-included-ranges", &args, 2)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-set-included-ranges", args[0])?;
    let current_ranges = parser_record_slot(args[0], runtime::PARSER_SLOT_INCLUDED_RANGES)?;
    // GNU `CHECK_CONS` runs before `Fequal` (`src/treesit.c:2734-2738`).
    // Nil skips the check. Any other non-cons signals `consp`.
    if !args[1].is_nil() && !args[1].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), args[1]],
        ));
    }
    // `try_equal_value_swp` is Lisp `equal`: the spine walk, and a signal
    // when a car nest passes depth 200.
    if neovm_value::value::try_equal_value_swp(
        &current_ranges,
        &args[1],
        0,
        eval.symbols_with_pos_enabled,
    )? {
        return Ok(Value::NIL);
    }

    let buffer = {
        let parser = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| parser_deleted_error(args[0]))?;
        eval.edit
            .buffers
            .get(parser.orig_buffer_id())
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Parser buffer has been killed")],
                )
            })?
    };

    let ts_ranges = if args[1].is_nil() {
        Vec::new()
    } else {
        let mut last_point = buffer.accessible_char_region().start_lisp().as_i64();
        let range_values = neovm_value::value::list_to_vec(&args[1]).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), args[1]],
            )
        })?;
        let mut ranges = Vec::new();
        for value in range_values {
            let (start_pos, end_pos) =
                validate_treesit_included_range(buffer, value, args[1], &mut last_point)?;
            let start = lisp_pos_to_relative_byte(buffer, start_pos);
            let end = lisp_pos_to_relative_byte(buffer, end_pos);
            // GNU `treesit_make_ts_ranges`: "We don't care about points, put
            // in dummy values."  Computing real ones meant copying the whole
            // buffer and scanning it for line breaks on every call.
            ranges.push(TSRange {
                start_byte: start,
                end_byte: end,
                start_point: Point { row: 0, column: 0 },
                end_point: Point { row: 0, column: 0 },
            });
        }
        ranges
    };

    // GNU catches up with the narrowing situation before it changes the ranges
    // (`Ftreesit_parser_set_included_ranges`, `src/treesit.c:2744-2746`).
    let current_revision = {
        let orig_buffer_id = eval
            .treesit
            .parser(parser_id)
            .ok_or_else(|| parser_deleted_error(args[0]))?
            .orig_buffer_id();
        let buffer = eval.edit.buffers.get(orig_buffer_id).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
        let revision = ParserInputRevision::for_buffer(buffer);
        eval.treesit.sync_visible_region(parser_id, buffer);
        revision
    };

    let parser = eval
        .treesit
        .parser_mut(parser_id)
        .ok_or_else(|| parser_deleted_error(args[0]))?;
    parser
        .parser_mut()
        .set_included_ranges(&ts_ranges)
        .map_err(|_err| {
            signal(
                "treesit-range-invalid",
                vec![
                    Value::string("Something went wrong when setting ranges"),
                    args[1],
                ],
            )
        })?;
    // GNU only flags a reparse here and keeps the tree (`src/treesit.c:2770`).
    // The next parse diffs the new ranges against it, which is what keeps the
    // affected ranges reported to `treesit--font-lock-mark-ranges-to-fontify`
    // down to the text the range change really touched.
    parser.set_freshness(if parser.tree().is_some() {
        ParserFreshness::ReparsePending(current_revision)
    } else {
        ParserFreshness::Unparsed
    });
    parser.last_changed_ranges_mut().clear();
    if !args[0].set_record_slot(runtime::PARSER_SLOT_INCLUDED_RANGES, args[1]) {
        return Err(signal(
            "error",
            vec![Value::string("Failed to update parser included ranges")],
        ));
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_tag(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_parser_tag_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_tag_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-tag", &args, 1)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-tag", args[0])?;
    parser_record_slot(args[0], PARSER_SLOT_TAG)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_treesit_pattern_expand(args: Vec<Value>) -> EvalResult {
    builtin_treesit_pattern_expand_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_pattern_expand_in_state(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_pattern_expand_in_state_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_pattern_expand_in_state_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_treesit_pattern_expand_with_symbols(args, eval.symbol_mode())
}

fn builtin_treesit_pattern_expand_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("treesit-pattern-expand", &args, 1)?;
    Ok(Value::string(expand_pattern_value(args[0], mode)?))
}

#[derive(Clone, Copy)]
struct QueryCaptureNode {
    index: u32,
    node: tree_sitter::ffi::TSNode,
    value: Value,
}

struct QueryMatchNodes {
    pattern_index: usize,
    captures: Vec<QueryCaptureNode>,
}

fn query_predicate_capture(
    query_match: &QueryMatchNodes,
    capture_index: u32,
    capture_names: &[String],
) -> Result<QueryCaptureNode, Flow> {
    query_match
        .captures
        .iter()
        // GNU builds the match's capture list with `cons` before predicate
        // evaluation, so the last occurrence of a repeated capture wins.
        .rev()
        .find(|capture| capture.index == capture_index)
        .copied()
        .ok_or_else(|| {
            let name = capture_names
                .get(capture_index as usize)
                .map(String::as_str)
                .unwrap_or("unknown");
            signal(
                LispCondition::TreesitQueryError,
                vec![
                    Value::string("Cannot find captured node"),
                    Value::from_sym_id(intern(name)),
                    Value::string(
                        "A predicate can only refer to captured nodes in the same pattern",
                    ),
                ],
            )
        })
}

fn query_predicate_capture_text(
    source: &QueryPredicateSource<'_>,
    query_match: &QueryMatchNodes,
    capture_index: u32,
    capture_names: &[String],
) -> Result<LispString, Flow> {
    let capture = query_predicate_capture(query_match, capture_index, capture_names)?;
    let node = unsafe { tree_sitter::Node::from_raw(capture.node) };
    source
        .slice(node.start_byte(), node.end_byte())
        .ok_or_else(|| treesit_query_error("Captured node falls outside the parser source"))
}

/// The text a predicate compares: the parser's buffer plus the visible-window
/// start its tree offsets are relative to, read on demand (GNU
/// `treesit_predicate_capture_text` builds the string from the buffer too).
struct QueryPredicateSource<'a> {
    buffer: &'a Buffer,
    visible_start: EmacsBytePos,
}

impl QueryPredicateSource<'_> {
    #[doc(hidden)]
    pub fn slice(&self, start: usize, end: usize) -> Option<LispString> {
        let start = self.visible_start.get().checked_add(start)?;
        let end = self.visible_start.get().checked_add(end)?;
        if start > end || end > self.buffer.full_emacs_byte_range().end().get() {
            return None;
        }
        Some(
            self.buffer
                .buffer_substring_lisp_string_no_properties_range(EmacsByteRange::new(
                    EmacsBytePos::new(start),
                    EmacsBytePos::new(end),
                )),
        )
    }
}

fn query_predicate_parser_source(
    eval: &super::eval::Context,
    parser_id: u64,
) -> Result<QueryPredicateSource<'_>, Flow> {
    let parser = eval
        .treesit
        .parser(parser_id)
        .ok_or_else(|| treesit_query_error("Missing tree-sitter parser source"))?;
    let visible_start = parser_visible_start(parser)
        .ok_or_else(|| treesit_query_error("Missing tree-sitter parser source"))?;
    let buffer = eval
        .edit
        .buffers
        .get(parser.orig_buffer_id())
        .ok_or_else(|| treesit_query_error("Missing tree-sitter parser source"))?;
    Ok(QueryPredicateSource {
        buffer,
        visible_start,
    })
}

fn query_predicate_arg_text(
    source: &QueryPredicateSource<'_>,
    query_match: &QueryMatchNodes,
    capture_names: &[String],
    arg: &runtime::QueryPredicateArg,
) -> Result<LispString, Flow> {
    match arg {
        runtime::QueryPredicateArg::Capture(index) => {
            query_predicate_capture_text(source, query_match, *index, capture_names)
        }
        runtime::QueryPredicateArg::String(string) => Ok(LispString::from_utf8(string)),
    }
}

fn query_predicate_equal(
    eval: &super::eval::Context,
    parser_id: u64,
    query_match: &QueryMatchNodes,
    capture_names: &[String],
    args: &[runtime::QueryPredicateArg],
) -> Result<bool, Flow> {
    if args.len() != 2 {
        return Err(signal(
            LispCondition::TreesitQueryError,
            vec![
                Value::string("Predicate `equal' requires two arguments but got"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let source = query_predicate_parser_source(eval, parser_id)?;
    let left = query_predicate_arg_text(&source, query_match, capture_names, &args[0])?;
    let right = query_predicate_arg_text(&source, query_match, capture_names, &args[1])?;
    Ok(left.schars() == right.schars()
        && left.sbytes() == right.sbytes()
        && left.as_bytes() == right.as_bytes())
}

fn query_predicate_match(
    eval: &mut super::eval::Context,
    parser_buffer_id: BufferId,
    parser_source_start: EmacsBytePos,
    query_match: &QueryMatchNodes,
    capture_names: &[String],
    args: &[runtime::QueryPredicateArg],
) -> Result<bool, Flow> {
    if args.len() != 2 {
        return Err(signal(
            LispCondition::TreesitQueryError,
            vec![
                Value::string("Predicate `match?' requires two arguments but got"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let (regexp, capture_index) = match (&args[0], &args[1]) {
        (
            runtime::QueryPredicateArg::String(regexp),
            runtime::QueryPredicateArg::Capture(index),
        )
        | (
            runtime::QueryPredicateArg::Capture(index),
            runtime::QueryPredicateArg::String(regexp),
        ) => (regexp, *index),
        _ => {
            return Err(signal(
                LispCondition::TreesitQueryError,
                vec![
                    Value::string(
                        "Predicate `match?' takes a regexp and a node capture (order doesn't matter), but got",
                    ),
                    Value::fixnum(args.len() as i64),
                ],
            ));
        }
    };
    let capture = query_predicate_capture(query_match, capture_index, capture_names)?;
    let node = unsafe { tree_sitter::Node::from_raw(capture.node) };
    let result = {
        let buffer = eval.edit.buffers.get(parser_buffer_id).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Parser buffer has been killed")],
            )
        })?;
        let start = parser_source_start
            .get()
            .checked_add(node.start_byte())
            .ok_or_else(|| treesit_query_error("Captured node byte range overflow"))?;
        let end = parser_source_start
            .get()
            .checked_add(node.end_byte())
            .ok_or_else(|| treesit_query_error("Captured node byte range overflow"))?;
        let range = EmacsByteRange::new(EmacsBytePos::new(start), EmacsBytePos::new(end));
        if range.end() > buffer.full_emacs_byte_range().end() {
            return Err(treesit_query_error(
                "Captured node falls outside the parser buffer",
            ));
        }
        neovm_text::emacs_core::regex::treesit_predicate_match_lisp(
            buffer,
            &LispString::from_utf8(regexp),
            range,
        )
    };
    eval.maybe_quit()?;
    result.map_err(super::search::regex_error_signal)
}

fn query_predicate_pred(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_buffer_id: BufferId,
    query_match: &QueryMatchNodes,
    capture_names: &[String],
    args: &[runtime::QueryPredicateArg],
) -> Result<bool, Flow> {
    if args.len() < 2 {
        return Err(signal(
            LispCondition::TreesitQueryError,
            vec![
                Value::string("Predicate `pred' requires at least two arguments, but only got"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    let runtime::QueryPredicateArg::String(function_name) = &args[0] else {
        return Err(treesit_query_error(
            "Predicate `pred' requires a function name followed by node captures",
        ));
    };
    let function = Value::from_sym_id(intern((function_name).as_ref()));
    let mut nodes = Vec::with_capacity(args.len() - 1);
    for arg in &args[1..] {
        let runtime::QueryPredicateArg::Capture(capture_index) = arg else {
            return Err(treesit_query_error(
                "Predicate `pred' arguments after the function must be node captures",
            ));
        };
        let capture = query_predicate_capture(query_match, *capture_index, capture_names)?;
        nodes.push(capture.value);
    }

    let generation = eval
        .treesit
        .parser(parser_id)
        .ok_or_else(|| treesit_query_error("Missing tree-sitter parser"))?
        .generation();
    let saved_buffer = eval.edit.buffers.current_buffer_id();
    if saved_buffer != Some(parser_buffer_id) {
        eval.set_current_buffer_unrecorded(parser_buffer_id)?;
    }
    let call_result = eval.funcall_general(function, nodes);
    if let Some(saved_buffer) = saved_buffer {
        eval.restore_current_buffer_if_live(saved_buffer);
    }
    let value = call_result?;
    if eval
        .treesit
        .parser(parser_id)
        .is_none_or(|parser| parser.generation() != generation)
    {
        return Err(signal(LispCondition::TreesitQueryError, vec![function]));
    }
    Ok(!value.is_nil())
}

fn query_match_passes_predicates(
    eval: &mut super::eval::Context,
    parser_id: u64,
    parser_buffer_id: BufferId,
    parser_source_start: EmacsBytePos,
    query_match: &QueryMatchNodes,
    capture_names: &[String],
    predicates: &[runtime::QueryPredicate],
) -> Result<bool, Flow> {
    for predicate in predicates {
        let Some(runtime::QueryPredicateArg::String(operator)) = predicate.steps().first() else {
            return Err(treesit_query_error(
                "Tree-sitter predicate must start with a function name",
            ));
        };
        let args = &predicate.steps()[1..];
        let passed = match operator.as_str() {
            "eq?" => query_predicate_equal(eval, parser_id, query_match, capture_names, args)?,
            "match?" => query_predicate_match(
                eval,
                parser_buffer_id,
                parser_source_start,
                query_match,
                capture_names,
                args,
            )?,
            "pred?" => query_predicate_pred(
                eval,
                parser_id,
                parser_buffer_id,
                query_match,
                capture_names,
                args,
            )?,
            _ => {
                return Err(signal(
                    LispCondition::TreesitQueryError,
                    vec![
                        Value::string("Invalid predicate"),
                        Value::string(operator),
                        Value::string(
                            "Currently Emacs only supports `equal', `match', and `pred' predicates",
                        ),
                    ],
                ));
            }
        };
        if !passed {
            return Ok(false);
        }
    }
    Ok(true)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_capture(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_query_capture_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_capture_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-query-capture", &args, 2, 6)?;
    if !query_like_p(args[1]) {
        return Err(query_type_error("treesit-query-capture", args[1]));
    }
    let input = resolve_node_input(eval, args[0], "treesit-query-capture")?;

    enum CaptureQuery {
        Compiled(u64),
        Ephemeral(runtime::EmacsQuery),
    }

    // GNU `Ftreesit_query_capture` -> `treesit_initialize_query`
    // (`src/treesit.c:3950-3988, 4063-4064`): uncompiled string/sexp queries
    // compile directly against `ts_parser_language(parser)` (the parser's
    // loaded `TSLanguage`), never by re-consulting `treesit-language-remap-alist`.
    // Pre-compiled queries are ensured compiled and then checked against the
    // parser's loaded `TSLanguage` (rather than unremapped Lisp symbols).
    let capture_query = if runtime::is_compiled_query(args[1]) {
        ensure_query_compiled(eval, args[1])?;
        let query_id = runtime::query_id(args[1])
            .ok_or_else(|| compiled_query_type_error("treesit-query-capture", args[1]))?;
        CaptureQuery::Compiled(query_id)
    } else {
        let parser_language = {
            let parser = eval
                .treesit
                .parser(input.parser_id)
                .ok_or_else(|| parser_deleted_error(input.parser_value))?;
            parser
                .language()
                .map(|lang| (*lang).clone())
                .ok_or_else(|| treesit_parse_error(input.parser_value))?
        };
        let source_string =
            expand_query_value("treesit-query-capture", args[1], eval.symbol_mode())?;
        let compiled = runtime::EmacsQuery::new(&parser_language, &source_string)
            .map_err(treesit_query_error_from_query)?;
        CaptureQuery::Ephemeral(compiled)
    };
    let byte_range = {
        let parser = eval
            .treesit
            .parser(input.parser_id)
            .ok_or_else(|| parser_deleted_error(input.parser_value))?;
        let buf = eval
            .edit
            .buffers
            .get(parser.orig_buffer_id())
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Parser buffer has been killed")],
                )
            })?;
        query_range_bytes(buf, &args, 2, 3)?
    };
    if byte_range
        .as_ref()
        .is_some_and(|range| range.start == 0 && range.end == 0)
    {
        return Ok(Value::NIL);
    }
    let node_only = args.get(4).is_some_and(|value| !value.is_nil());
    let grouped = args.get(5).is_some_and(|value| !value.is_nil());

    let (capture_names, predicates, raw_matches, parser_buffer_id, parser_source_start) = {
        let parser = eval
            .treesit
            .parser(input.parser_id)
            .ok_or_else(|| parser_deleted_error(input.parser_value))?;
        if parser.tree().is_none() {
            return Err(treesit_parse_error(input.parser_value));
        }
        let query = match &capture_query {
            CaptureQuery::Compiled(query_id) => eval
                .treesit
                .query(*query_id)
                .and_then(|entry| entry.compiled())
                .ok_or_else(|| compiled_query_type_error("treesit-query-capture", args[1]))?,
            CaptureQuery::Ephemeral(ephemeral) => ephemeral,
        };
        let loaded_parser_lang = parser
            .language()
            .ok_or_else(|| treesit_parse_error(input.parser_value))?;
        if query.language() != &*loaded_parser_lang {
            let expected = parser_record_slot(input.parser_value, PARSER_SLOT_LANGUAGE)
                .ok()
                .and_then(|v| v.as_symbol_name(eval.symbol_mode()))
                .unwrap_or("unknown");
            return Err(treesit_query_error(format!(
                "Query language mismatch: expected `{expected}`"
            )));
        }
        let capture_names = query.capture_names().to_vec();
        let predicates = query.predicates().to_vec();
        // SAFETY: `input.node_raw` names `parser`'s current live tree (via
        // `insert_node`/`apply_parser_edits` + `ensure_current_node` or
        // `parser.root_raw()`), `parser.tree()` was verified non-`None` above,
        // `query.language() == &*loaded_parser_lang` was verified directly on
        // the loaded `TSLanguage` pointers above (never via unremapped Lisp
        // symbols), and `eval.treesit` is immutably borrowed for the duration
        // of this call.
        let raw_matches =
            unsafe { query.matches(input.node_raw, byte_range) }.map_err(treesit_query_error)?;
        (
            capture_names,
            predicates,
            raw_matches,
            parser.orig_buffer_id(),
            eval.edit
                .buffers
                .get(parser.orig_buffer_id())
                .expect("parser buffer checked above")
                .accessible_emacs_byte_range()
                .start(),
        )
    };

    let root_scope = eval.save_specpdl_roots();
    let result = (|| -> EvalResult {
        let mut matches = Vec::new();
        for raw_match in raw_matches {
            let pattern_index = raw_match.pattern_index();
            let mut captures = Vec::with_capacity(raw_match.captures_len());
            for raw_capture in raw_match.into_captures() {
                let value = make_node_value_for_parser(eval, input.parser_id, unsafe {
                    tree_sitter::Node::from_raw(raw_capture.node())
                });
                eval.push_specpdl_root(value);
                captures.push(QueryCaptureNode {
                    index: raw_capture.index(),
                    node: raw_capture.node(),
                    value,
                });
            }
            let query_match = QueryMatchNodes {
                pattern_index,
                captures,
            };
            let pattern_predicates = predicates
                .get(query_match.pattern_index)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if query_match_passes_predicates(
                eval,
                input.parser_id,
                parser_buffer_id,
                parser_source_start,
                &query_match,
                &capture_names,
                pattern_predicates,
            )? {
                matches.push(query_match);
            }
        }

        let result = if grouped {
            Value::list(
                matches
                    .into_iter()
                    .map(|query_match| {
                        Value::list(
                            query_match
                                .captures
                                .into_iter()
                                .map(|capture| {
                                    if node_only {
                                        capture.value
                                    } else {
                                        Value::cons(
                                            Value::from_sym_id(intern(
                                                (&capture_names[capture.index as usize]).as_ref(),
                                            )),
                                            capture.value,
                                        )
                                    }
                                })
                                .collect(),
                        )
                    })
                    .collect(),
            )
        } else {
            Value::list(
                matches
                    .into_iter()
                    .flat_map(|query_match| query_match.captures)
                    .map(|capture| {
                        if node_only {
                            capture.value
                        } else {
                            Value::cons(
                                Value::from_sym_id(intern(
                                    (&capture_names[capture.index as usize]).as_ref(),
                                )),
                                capture.value,
                            )
                        }
                    })
                    .collect(),
            )
        };
        Ok(result)
    })();
    eval.restore_specpdl_roots(root_scope);
    result
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_compile(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_query_compile_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_compile_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-query-compile", &args, 2, 3)?;
    let query = args[1];
    if !query_like_p(query) {
        return Err(query_type_error("treesit-query-compile", query));
    }

    let language = expect_symbol_or_nil("treesit-query-compile", args[0], eval.symbol_mode())?;
    let eager = args.get(2).is_some_and(|value| !value.is_nil());

    if runtime::is_compiled_query(query) {
        if eager {
            ensure_query_compiled(eval, query)?;
        }
        return Ok(query);
    }

    let language_sym = parse_symbol_arg("treesit-query-compile", &language, eval.symbol_mode())?;
    let id = eval.treesit.insert_query(language_sym);
    let value = runtime::make_query_value(id, language, query);
    if eager {
        ensure_query_compiled(eval, value)?;
    }
    Ok(value)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_eagerly_compiled_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_query_eagerly_compiled_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_eagerly_compiled_p_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-query-eagerly-compiled-p", &args, 1)?;
    let id = runtime::query_id(args[0])
        .ok_or_else(|| compiled_query_type_error("treesit-query-eagerly-compiled-p", args[0]))?;
    let compiled = eval
        .treesit
        .query(id)
        .and_then(|entry| entry.compiled())
        .is_some();
    Ok(if compiled { Value::T } else { Value::NIL })
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_treesit_query_expand(args: Vec<Value>) -> EvalResult {
    builtin_treesit_query_expand_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_expand_in_state(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_query_expand_in_state_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_expand_in_state_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_treesit_query_expand_with_symbols(args, eval.symbol_mode())
}

fn builtin_treesit_query_expand_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("treesit-query-expand", &args, 1)?;
    let source = match args[0] {
        value if runtime::is_compiled_query(value) => query_record_slot(value, QUERY_SLOT_SOURCE)?,
        value => value,
    };
    Ok(Value::string(expand_query_value(
        "treesit-query-expand",
        source,
        mode,
    )?))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_language(args: Vec<Value>) -> EvalResult {
    builtin_treesit_query_language_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_language_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-query-language", &args, 1)?;
    let _ = runtime::query_id(args[0])
        .ok_or_else(|| compiled_query_type_error("treesit-query-language", args[0]))?;
    query_record_slot(args[0], QUERY_SLOT_LANGUAGE)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_p(args: Vec<Value>) -> EvalResult {
    builtin_treesit_query_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_p_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-query-p", &args, 1)?;
    Ok(if query_like_p(args[0]) {
        Value::T
    } else {
        Value::NIL
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_query_source(args: Vec<Value>) -> EvalResult {
    builtin_treesit_query_source_slice(&args)
}

#[doc(hidden)]
pub fn builtin_treesit_query_source_slice(args: &[Value]) -> EvalResult {
    expect_args("treesit-query-source", &args, 1)?;
    let _ = runtime::query_id(args[0])
        .ok_or_else(|| compiled_query_type_error("treesit-query-source", args[0]))?;
    query_record_slot(args[0], QUERY_SLOT_SOURCE)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_search_forward(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_search_forward_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_search_forward_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-search-forward", &args, 2, 4)?;
    let handle = ensure_current_node(eval, "treesit-search-forward", args[0])?;
    let parser_value = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?
        .value();
    let forward = args.get(2).is_none_or(|value| value.is_nil());
    let named_only = args.get(3).is_none_or(|value| value.is_nil());
    if PurePredicate::try_parse(eval, args[1]).is_none()
        && !validate_predicate_or_ignore_missing(eval, parser_value, args[1], true)?
    {
        return Ok(Value::NIL);
    }
    let mut share = walk_share(eval, handle.parser_id);
    let walk = parser_tree_clone(eval, handle.parser_id, args[0])?;
    // SAFETY: every `NodeEntry.raw` names the parser's current tree
    // (`insert_node` enforces it and `apply_parser_edits` retargets it), and
    // `walk` was just cloned from that live tree.
    let start = unsafe { node_on_clone(eval, handle.parser_id, &walk, handle.raw, &mut share) };
    let root_scope = eval.save_specpdl_roots();
    for value in [args[0], args[1], parser_value] {
        if value.is_heap_object() {
            eval.push_specpdl_root(value);
        }
    }
    let outcome = match search_forward_impl(
        eval,
        handle.parser_id,
        parser_value,
        start,
        args[1],
        forward,
        named_only,
        share,
    )
    .kinded()
    {
        Ok(Some(node)) => match project_node_to_parser(eval, handle.parser_id, node, share) {
            Some(raw) => {
                // Neomacs choice, not GNU. After an unguarded dotted reparse, GNU
                // returns a node of the tree `ts_tree_delete` freed (`src/treesit.c:1945`),
                // which is UB. This projects the clone node onto the live tree.
                // SAFETY: `project_node_to_parser` returned a `TSNode` from `handle.parser_id`'s live tree.
                Ok(unsafe { make_node_value_from_raw(eval, handle.parser_id, raw) })
            }
            None => Err(treesit_buffer_changed(args[1])),
        },
        Ok(None) => Ok(Value::NIL),
        Err(FlowKind::Signal(sig)) if sig.symbol == intern("treesit-predicate-not-found") => {
            Ok(Value::NIL)
        }
        Err(err) => Err(Flow::from_kind(err)),
    };
    eval.restore_specpdl_roots(root_scope);
    outcome
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_search_subtree(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_search_subtree_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_search_subtree_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-search-subtree", &args, 2, 5)?;
    let handle = ensure_current_node(eval, "treesit-search-subtree", args[0])?;
    let parser_value = eval
        .treesit
        .parser(handle.parser_id)
        .ok_or_else(|| node_outdated_error(args[0]))?
        .value();
    let forward = args.get(2).is_none_or(|value| value.is_nil());
    let named_only = args.get(3).is_none_or(|value| value.is_nil());
    let depth = match args.get(4).copied().unwrap_or(Value::NIL) {
        value if value.is_nil() => 1000,
        value => expect_fixnum(&value)?,
    };
    if PurePredicate::try_parse(eval, args[1]).is_none()
        && !validate_predicate_or_ignore_missing(eval, parser_value, args[1], true)?
    {
        return Ok(Value::NIL);
    }
    let mut share = walk_share(eval, handle.parser_id);
    let walk = parser_tree_clone(eval, handle.parser_id, args[0])?;
    // SAFETY: every `NodeEntry.raw` names the parser's current tree
    // (`insert_node` enforces it and `apply_parser_edits` retargets it), and
    // `walk` was just cloned from that live tree.
    let start = unsafe { node_on_clone(eval, handle.parser_id, &walk, handle.raw, &mut share) };
    let root_scope = eval.save_specpdl_roots();
    for value in [args[0], args[1], parser_value] {
        if value.is_heap_object() {
            eval.push_specpdl_root(value);
        }
    }
    let outcome = match search_subtree_impl(
        eval,
        handle.parser_id,
        parser_value,
        start,
        args[1],
        forward,
        named_only,
        depth,
        false,
        share,
    )
    .kinded()
    {
        Ok(Some(node)) => match project_node_to_parser(eval, handle.parser_id, node, share) {
            Some(raw) => {
                // Neomacs choice, not GNU. After an unguarded dotted reparse, GNU
                // returns a node of the tree `ts_tree_delete` freed (`src/treesit.c:1945`),
                // which is UB. This projects the clone node onto the live tree.
                // SAFETY: `project_node_to_parser` returned a `TSNode` from `handle.parser_id`'s live tree.
                Ok(unsafe { make_node_value_from_raw(eval, handle.parser_id, raw) })
            }
            None => Err(treesit_buffer_changed(args[1])),
        },
        Ok(None) => Ok(Value::NIL),
        Err(FlowKind::Signal(sig)) if sig.symbol == intern("treesit-predicate-not-found") => {
            Ok(Value::NIL)
        }
        Err(err) => Err(Flow::from_kind(err)),
    };
    eval.restore_specpdl_roots(root_scope);
    outcome
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_subtree_stat(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_subtree_stat_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_subtree_stat_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-subtree-stat", &args, 1)?;
    let handle = ensure_current_node(eval, "treesit-subtree-stat", args[0])?;
    let (depth, width, count) = subtree_stats(unsafe { tree_sitter::Node::from_raw(handle.raw) });
    Ok(Value::list(vec![
        Value::fixnum(depth),
        Value::fixnum(width),
        Value::fixnum(count),
    ]))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_grammar_location(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_grammar_location_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_grammar_location_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-grammar-location", &args, 1)?;
    let language = parse_symbol_arg("treesit-grammar-location", &args[0], eval.symbol_mode())?;
    match load_language(eval, language) {
        Ok((_, filename)) => Ok(filename.map_or(Value::NIL, Value::string)),
        Err(_) => Ok(Value::NIL),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_tracking_line_column_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_tracking_line_column_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_tracking_line_column_p_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("treesit-tracking-line-column-p", &args, 0, 1)?;
    let buffer_id = match args.first().copied().unwrap_or(Value::NIL) {
        value if value.is_nil() => eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        value => expect_buffer_id(&value)?,
    };
    Ok(if eval.treesit.linecol_cache(buffer_id).is_some() {
        Value::T
    } else {
        Value::NIL
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_tracking_line_column_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_tracking_line_column_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_tracking_line_column_p_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-tracking-line-column-p", &args, 1)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-tracking-line-column-p", args[0])?;
    let tracking = eval
        .treesit
        .parser(parser_id)
        .ok_or_else(|| parser_deleted_error(args[0]))?
        .tracking_linecol();
    Ok(if tracking { Value::T } else { Value::NIL })
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_embed_level(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_embed_level_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_embed_level_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-embed-level", &args, 1)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-embed-level", args[0])?;
    parser_record_slot(args[0], PARSER_SLOT_EMBED_LEVEL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_set_embed_level(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_set_embed_level_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_set_embed_level_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-set-embed-level", &args, 2)?;
    let _ = expect_live_parser_id(eval, "treesit-parser-set-embed-level", args[0])?;
    let level = if args[1].is_nil() {
        Value::NIL
    } else {
        let level = expect_wholenump(&args[1])?;
        Value::fixnum(level)
    };
    if !args[0].set_record_slot(PARSER_SLOT_EMBED_LEVEL, level) {
        return Err(signal(
            "error",
            vec![Value::string("Failed to update parser embed level")],
        ));
    }
    Ok(level)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parse_string(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parse_string_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parse_string_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parse-string", &args, 2)?;
    let language = expect_symbol_or_nil("treesit-parse-string", args[1], eval.symbol_mode())?;
    if language.is_nil() {
        return Err(query_type_error("treesit-parse-string", language));
    }
    // Anchored on the heap rather than on the whole `Context`: the borrow
    // still blocks every safepoint (all of them are `&mut Context`) while
    // leaving the disjoint `eval.buffers` mutations below alone.  This is
    // DIVERGENCES.md 175 §5's one measured false positive of
    // `Context::lisp_string`, landed rather than reverted.
    let text = args[0].expect_lisp_string_in(eval.tagged_heap.heap_ref())?;
    let name = format!(" *treesit-parse-string-{}*", eval.treesit.roots().len() + 1);
    let buffer_id = eval
        .edit
        .buffers
        .create_buffer_with_hook_inhibition(&name, true);
    // GNU selects the scratch buffer only around `insert1` and selects the
    // caller's buffer again BEFORE creating the parser (treesit.c:2874-2879),
    // so a failing parser creation leaves the caller's buffer current. The
    // insertion here names its buffer, so nothing needs selecting at all.
    // The scratch buffer was created with hook inhibition. The insert is that
    // decision's continuation, not a second before-change.
    let _ = eval
        .edit
        .buffers
        .insert_hook_inhibited_lisp(buffer_id, text);
    let parser = builtin_treesit_parser_create(
        eval,
        vec![
            language,
            Value::make_buffer(buffer_id),
            Value::T,
            Value::NIL,
        ],
    )?;
    if let Some(parser_id) = runtime::parser_id(parser)
        && let Some(entry) = eval.treesit.parser_mut(parser_id)
    {
        entry.set_need_to_gc_buffer(true);
    }
    builtin_treesit_parser_root_node(eval, vec![parser])
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_parser_changed_regions(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_parser_changed_regions_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_parser_changed_regions_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit-parser-changed-regions", &args, 1)?;
    let parser_id = expect_live_parser_id(eval, "treesit-parser-changed-regions", args[0])?;
    let changed_ranges = ensure_parser_parsed_with_changes(eval, parser_id)?;
    let Some(changed_ranges) = changed_ranges else {
        return Ok(Value::NIL);
    };
    if changed_ranges.is_empty() {
        return Ok(Value::NIL);
    }
    let regions = changed_ranges_to_lisp(eval, parser_id, &changed_ranges)?;
    let notifiers =
        neovm_value::value::list_to_vec(&parser_record_slot(args[0], PARSER_SLOT_NOTIFIERS)?)
            .unwrap_or_default();
    let root_scope = eval.save_specpdl_roots();
    for value in [args[0], regions]
        .into_iter()
        .chain(notifiers.iter().copied())
    {
        if value.is_heap_object() {
            eval.push_specpdl_root(value);
        }
    }
    let outcome = (|| -> EvalResult {
        for notifier in notifiers {
            let _ = eval.funcall_general(notifier, vec![regions, args[0]])?;
        }
        Ok(regions)
    })();
    eval.restore_specpdl_roots(root_scope);
    outcome
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_linecol_at(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_treesit_linecol_at_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_linecol_at_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit--linecol-at", &args, 1)?;
    let pos = expect_number(&args[0])? as i64;
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let buffer = eval
        .edit
        .buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let byte_offset = lisp_pos_to_relative_byte(buffer, pos);
    let hint = eval
        .treesit
        .linecol_cache(buffer_id)
        .unwrap_or(runtime::LineColCache::from_parts(1, 1, 0));
    let linecol = byte_offset_to_linecol(buffer, byte_offset, hint);
    Ok(Value::cons(
        Value::fixnum(linecol.line()),
        Value::fixnum(linecol.col()),
    ))
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_linecol_cache_set(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_linecol_cache_set_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_linecol_cache_set_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit--linecol-cache-set", &args, 3)?;
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let line = expect_fixnum(&args[0])?;
    let col = expect_fixnum(&args[1])?;
    let bytepos = expect_fixnum(&args[2])?;
    eval.treesit.set_linecol_cache(
        buffer_id,
        runtime::LineColCache::from_parts(line, col, bytepos.max(0) as usize),
    );
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_treesit_linecol_cache(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_treesit_linecol_cache_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_treesit_linecol_cache_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("treesit--linecol-cache", &args, 0)?;
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let Some(cache) = eval.treesit.linecol_cache(buffer_id) else {
        return Ok(Value::NIL);
    };
    let buffer = eval
        .edit
        .buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let pos = byte_offset_to_lisp_pos(
        buffer,
        buffer.accessible_emacs_byte_range().start(),
        cache.bytepos(),
    );
    Ok(Value::list(vec![
        Value::keyword(":line"),
        Value::fixnum(cache.line()),
        Value::keyword(":col"),
        Value::fixnum(cache.col()),
        Value::keyword(":pos"),
        pos,
        Value::keyword(":bytepos"),
        Value::fixnum(cache.bytepos() as i64),
    ]))
}

#[cfg(test)]
#[path = "tests/treesit_freshness_test.rs"]
mod freshness_tests;

#[cfg(test)]
#[path = "treesit/tests/treesit_test.rs"]
mod tests;
