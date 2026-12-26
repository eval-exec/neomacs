#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Architecture guard: a production `canonicalize` ident is forbidden outside
//! `neovm-value`'s `host_path` seam.
//!
//! On Windows, `std::fs::canonicalize` returns verbatim `\\?\` paths that leak
//! into Lisp variables (`data-directory`, `exec-directory`, `shell-file-name`,
//! `load-path`, `pdumper-stats`) as `//?/C:/...` unless simplified under the
//! round-trip rules in `canonicalize_host_path`. Routing every production
//! canonicalization through that seam closes the leak.
//!
//! This scanner does not use the shared `LOWER_CRATES` list in
//! `production_source_roots.rs`. Widening that list would make every other
//! architecture scanner walk the new trees. The list below is this guard's
//! own product-crate walk: every `crates/<crate>/src` except the named
//! harness and tooling crates.
//!
//! The walk is `crates/<name>/src` for each direct workspace member. Nested
//! crate directories and `build.rs` are outside it. Today's `build.rs`
//! canonicalizations compare a workspace root with `git rev-parse` or serve
//! tooling; they do not feed a path into Lisp.
//!
//! A file is skipped only when it is proven test-only: a walk from the crate
//! roots (`src/lib.rs`, `src/main.rs`, `src/bin/<name>.rs`, and
//! `src/bin/<name>/main.rs`) reaches it, and the production walk, which stops
//! at test gates, does not. A file no root reaches is scanned. Inline modules
//! resolve their children from the module path. A macro invocation's own
//! tokens are parsed the same way as a brace group inside it. A `$` template
//! fails closed when it holds `include!`, an out-of-line `mod $name;`, or
//! `#[path`. An inline `mod $name { ... }` stays unexpanded. A `use` that
//! names `include` fails closed. `#[path]` inside an inline module resolves
//! from that module's directory.
//!
//! `include!(concat!(env!("OUT_DIR"), ...))` is a generated binding, not a
//! sibling source file, so it is not an escape. Any other `include!` whose
//! argument is not a string literal fails closed. A `#[path]` or
//! `include!("...")` that resolves outside `src/` without a `cfg(test)` /
//! `test-support` gate fails this guard when the declaring file is production
//! or is an unreached file that is not a test path, and so does
//! `#[cfg_attr(..., path = ...)]`. An unreached file under `tests/` is not a
//! crate module (trybuild inputs live there); it is scanned, and its paths
//! are not product edges.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use syn::ext::IdentExt;
use syn::visit::Visit;

use super::architecture_production_source_roots::{ProductionSourceFile, crates_dir};

const SEAM_OWNER_SUFFIX: &str = "neovm-value/src/system_vocab/host_path.rs";

/// Harness and tooling crates. Their `src/` is not editor product code.
/// `neovm-oracle-tests` is an oracle harness; it is not in the shared
/// production-root exclusion comment because that comment predates this walk.
const EXCLUDED_CRATES: &[&str] = &[
    "xtask",
    "neomacs-perf",
    "neomacs-diagnostics",
    "neomacs-cli-tests",
    "neomacs-gui-tests",
    "neomacs-tui-tests",
    "neomacs-melpa-tests",
    "neomacs-melpa-test-support",
    "neomacs-test-env",
    "neomacs-test-oracle",
    "neomacs-parity-reference",
    "neovm-oracle-tests",
];

/// Named production files that contain a `canonicalize` ident which is not
/// `std::fs::canonicalize` / `Path::canonicalize`, or that cannot take the
/// seam without pulling `neovm-value` into a fixture crate.
///
/// Each reason must stay true. The third field is the finder's exact rendered
/// hit list, in visit order. A new call in the file fails, and so does a
/// deleted one.
const ALLOWED_EXCEPTIONS: &[(&str, &str, &[&str])] = &[
    (
        "neomacs-webview/src/platform/windows/mod.rs",
        "Windows-only profile-slot ownership compare. Both sides of the compare are case-folded and the result is never returned to Lisp; neomacs-webview does not depend on neovm-value",
        &["std::fs::canonicalize"],
    ),
    (
        "neomacs-display-runtime/src/backend/wgpu/drm_device.rs",
        "Linux-only DRM sysfs resolver (`#[cfg(target_os = \"linux\")]` on the module). It reads only the node's file_name and never returns that path to Lisp",
        &["fs::canonicalize"],
    ),
    (
        "neomacs-infra/src/config_env/package_state.rs",
        "Straight-build fixture discovery. Both sides of the prefix compare are canonicalized, and only a repository directory name is kept. neomacs-infra does not depend on neovm-value",
        &["fs::canonicalize", "fs::canonicalize"],
    ),
    (
        "neomacs-infra/src/lib.rs",
        "Test-fixture sandbox root resolution. Both workspace and cache ancestor are canonicalized to detect symlinked target/ directories before choosing a host scratch directory; neomacs-infra is a fixture crate and does not depend on neovm-value",
        &["std::fs::canonicalize", "std::fs::canonicalize"],
    ),
    (
        "neomacs-renderer-wgpu/src/svg.rs",
        "SVG href confinement. The base directory and the candidate are both canonicalized before starts_with, then the file is read as bytes and the path is not returned to Lisp. neomacs-renderer-wgpu does not depend on neovm-value",
        &[".canonicalize()", ".canonicalize()"],
    ),
    (
        "neomacs-display-protocol/src/tty_palette.rs",
        "TtyPalette::canonicalize is tty-color-canonicalize (case-fold a color name). It does not touch the filesystem",
        &["Self::canonicalize"],
    ),
];

fn has_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut is_test = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                is_test = true;
            }
            Ok(())
        });
        is_test
    })
}

fn is_canonicalize_ident(ident: &syn::Ident) -> bool {
    ident.unraw() == "canonicalize"
}

fn token_stream_has_canonicalize(stream: &proc_macro2::TokenStream) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => {
            ident.to_string().trim_start_matches("r#") == "canonicalize"
        }
        proc_macro2::TokenTree::Group(group) => token_stream_has_canonicalize(&group.stream()),
        proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

struct CanonicalizeFinder {
    violations: Vec<String>,
}

impl<'ast> Visit<'ast> for CanonicalizeFinder {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_fn(self, node);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path
            .segments
            .last()
            .is_some_and(|segment| is_canonicalize_ident(&segment.ident))
        {
            let rendered = path
                .segments
                .iter()
                .map(|segment| segment.ident.unraw().to_string())
                .collect::<Vec<_>>()
                .join("::");
            self.violations.push(rendered);
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_use_name(&mut self, node: &'ast syn::UseName) {
        if is_canonicalize_ident(&node.ident) {
            self.violations.push("use canonicalize".to_string());
        }
        syn::visit::visit_use_name(self, node);
    }

    fn visit_use_rename(&mut self, node: &'ast syn::UseRename) {
        if is_canonicalize_ident(&node.ident) {
            self.violations
                .push(format!("use canonicalize as {}", node.rename.unraw()));
        }
        syn::visit::visit_use_rename(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if is_canonicalize_ident(&node.method) {
            self.violations.push(".canonicalize()".to_string());
        }
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if token_stream_has_canonicalize(&mac.tokens) {
            let name = mac
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_else(|| "macro".to_string());
            self.violations.push(format!("{name}!(...canonicalize...)"));
        }
        syn::visit::visit_macro(self, mac);
    }
}

/// Parse `source` and return every raw `canonicalize` hit the finder reports.
pub(super) fn raw_canonicalize_violations(source: &str) -> syn::Result<Vec<String>> {
    let parsed = syn::parse_file(source)?;
    let mut finder = CanonicalizeFinder {
        violations: Vec::new(),
    };
    finder.visit_file(&parsed);
    Ok(finder.violations)
}

fn attrs_are_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(attr_is_test_only)
}

fn attr_is_test_only(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    attr.parse_args::<syn::Meta>()
        .ok()
        .is_some_and(|meta| meta_is_test_only(&meta))
}

/// `cfg(test)` and `cfg(any(test, feature = "test-support"))` are test gates.
/// `all(...)` is a test gate when any conjunct is. `any(...)` is a test gate
/// only when every disjunct is, so `cfg(any(windows, test))` stays production.
fn meta_is_test_only(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::NameValue(name_value) => feature_is_test_support(name_value),
        syn::Meta::List(list) if list.path.is_ident("all") => {
            nested_metas(list).is_some_and(|items| items.iter().any(meta_is_test_only))
        }
        syn::Meta::List(list) if list.path.is_ident("any") => nested_metas(list)
            .is_some_and(|items| !items.is_empty() && items.iter().all(meta_is_test_only)),
        _ => false,
    }
}

fn feature_is_test_support(name_value: &syn::MetaNameValue) -> bool {
    if !name_value.path.is_ident("feature") {
        return false;
    }
    match &name_value.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(value),
            ..
        }) => value.value() == "test-support",
        _ => false,
    }
}

fn nested_metas(list: &syn::MetaList) -> Option<Vec<syn::Meta>> {
    list.parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        .ok()
        .map(|items| items.into_iter().collect())
}

fn cfg_attr_sets_path(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg_attr")
            && match &attr.meta {
                syn::Meta::List(list) => tokens_contain_ident(&list.tokens, "path"),
                syn::Meta::Path(_) | syn::Meta::NameValue(_) => false,
            }
    })
}

fn tokens_contain_ident(stream: &proc_macro2::TokenStream, name: &str) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => ident.unraw() == name,
        proc_macro2::TokenTree::Group(group) => tokens_contain_ident(&group.stream(), name),
        proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

fn path_attr_literal(attrs: &[syn::Attribute]) -> Option<String> {
    let attr = attrs.iter().find(|attr| attr.path().is_ident("path"))?;
    // `#[path = "file.rs"]` is a name-value meta. `parse_args` only reads
    // the tokens inside a list delimiter, so it misses this form.
    let value = match &attr.meta {
        syn::Meta::NameValue(name_value) => &name_value.value,
        syn::Meta::List(_) => {
            return attr.parse_args::<syn::LitStr>().ok().map(|lit| lit.value());
        }
        syn::Meta::Path(_) => return None,
    };
    match value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Some(lit.value()),
        _ => None,
    }
}

fn normalize_lexical(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Directory that holds `current_file`'s child modules.
///
/// `mod.rs`, `src/lib.rs`, `src/main.rs`, and a cargo bin root
/// `src/bin/<name>/main.rs` keep children in the same directory. Every other
/// file keeps them in a directory named after its stem. `src/bin/<name>.rs`
/// is a crate root whose children live in `src/bin/<name>/`, which is the
/// stem rule, so it stays on that path.
fn module_directory(current_file: &Path) -> PathBuf {
    let dir = current_file.parent().unwrap_or(current_file).to_path_buf();
    if children_live_beside_file(current_file) {
        return dir;
    }
    let mut beside = dir;
    if let Some(stem) = current_file.file_stem() {
        beside.push(stem);
    }
    beside
}

fn children_live_beside_file(current_file: &Path) -> bool {
    let Some(name) = current_file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name == "mod.rs" {
        return true;
    }
    let Some(parent) = current_file.parent() else {
        return false;
    };
    if (name == "lib.rs" || name == "main.rs") && parent.file_name().is_some_and(|dir| dir == "src")
    {
        return true;
    }
    // `src/bin/<name>/main.rs`: cargo's bin root. Children live in `<name>/`.
    name == "main.rs"
        && parent
            .parent()
            .and_then(|grand| grand.file_name())
            .is_some_and(|grand| grand == "bin")
}

fn workspace_relative_is_test_path(workspace_relative: &str) -> bool {
    let relative = workspace_relative
        .split_once("/src/")
        .map(|(_, rest)| rest)
        .unwrap_or(workspace_relative);
    relative.split('/').any(|component| component == "tests")
        || relative
            .rsplit('/')
            .next()
            .is_some_and(|name| name.starts_with("test_"))
}

/// Crate roots the declaration walk seeds. `bin/<name>.rs` and
/// `bin/<name>/main.rs` are cargo bin targets; a nested `main.rs` is not.
fn is_declaration_root(relative: &str) -> bool {
    if relative == "lib.rs" || relative == "main.rs" {
        return true;
    }
    let Some(rest) = relative.strip_prefix("bin/") else {
        return false;
    };
    if !rest.contains('/') {
        return true;
    }
    let mut parts = rest.split('/');
    let _crate_name = parts.next();
    parts.next() == Some("main.rs") && parts.next().is_none()
}

fn resolve_mod_file(
    current_file: &Path,
    mod_name: &str,
    path_lit: Option<&str>,
    inline_body: bool,
) -> PathBuf {
    if let Some(relative) = path_lit {
        // The Rust Reference ("The path attribute") makes a path inside an
        // inline module block relative to that module's directory. `mod name;`
        // already resolves from `module_directory`. A path on a file module
        // stays relative to the source file's directory.
        let base = if inline_body {
            module_directory(current_file)
        } else {
            current_file.parent().unwrap_or(current_file).to_path_buf()
        };
        return normalize_lexical(base.join(relative));
    }
    let base = module_directory(current_file);
    let as_file = base.join(format!("{mod_name}.rs"));
    if as_file.is_file() {
        return as_file;
    }
    base.join(mod_name).join("mod.rs")
}

struct DeclEdge {
    child_key: PathBuf,
    test_only: bool,
}

struct SourceEscape {
    parent_key: PathBuf,
    test_only: bool,
    detail: String,
}

struct DeclWalk {
    current_key: PathBuf,
    /// The file whose source is being parsed. Inline modules re-key
    /// `current_key` for child `#[path]` literals. `include!` is relative to
    /// this file, including inside an inline module. Escapes record this key
    /// as `parent_key`: the synthetic inline-module key is not a real file.
    file_key: PathBuf,
    src_root: PathBuf,
    test_only: bool,
    /// `current_key` was installed for an inline module body. Child `#[path]`
    /// literals resolve from `module_directory(current_key)`, which is the
    /// inline module's directory rather than the parent of a synthetic
    /// `<name>.rs` key.
    inline_body: bool,
    edges: Vec<DeclEdge>,
    escapes: Vec<SourceEscape>,
}

impl DeclWalk {
    fn note_target(&mut self, target: PathBuf, rendered: String) {
        let target = normalize_lexical(target);
        if target.starts_with(&self.src_root) {
            self.edges.push(DeclEdge {
                child_key: target,
                test_only: self.test_only,
            });
            return;
        }
        self.escapes.push(SourceEscape {
            parent_key: self.file_key.clone(),
            test_only: self.test_only,
            detail: rendered,
        });
    }

    fn note_opaque_macro(&mut self) {
        self.escapes.push(SourceEscape {
            parent_key: self.file_key.clone(),
            test_only: self.test_only,
            detail: "macro hides mod or include!".to_string(),
        });
    }

    fn note_include(&mut self, tokens: &proc_macro2::TokenStream) {
        if is_explicit_out_dir_include(tokens) {
            return;
        }
        if let Some(relative) = plain_include_literal(tokens) {
            if relative.contains("OUT_DIR") {
                return;
            }
            let dir = self
                .file_key
                .parent()
                .unwrap_or(&self.file_key)
                .to_path_buf();
            self.note_target(dir.join(&relative), format!("include!(\"{relative}\")"));
            return;
        }
        self.escapes.push(SourceEscape {
            parent_key: self.file_key.clone(),
            test_only: self.test_only,
            detail: "include!(<non-literal>)".to_string(),
        });
    }

    /// `parse_items` is true for an invocation's own token stream and for a
    /// brace group. Both are parsed when they flat-hold `mod` or `include!`
    /// and contain no `$`. A `$` template fails closed when that same group
    /// hides `include!`, a `path` ident inside `#[]`, or an out-of-line `mod`.
    /// A `$` in one group does not hide a sibling group. Other groups are
    /// walked so a nested brace can still be parsed (`cfg_select!` arms).
    fn walk_macro_groups(&mut self, stream: &proc_macro2::TokenStream) {
        self.consider_macro_stream(stream, true);
    }

    fn consider_macro_stream(&mut self, stream: &proc_macro2::TokenStream, parse_items: bool) {
        let flat_decl = flat_has_mod_item(stream) || flat_has_include_bang(stream);
        if parse_items && flat_decl && !stream_has_dollar(stream) {
            match syn::parse2::<syn::File>(stream.clone()) {
                Ok(file) => {
                    for item in &file.items {
                        self.visit_item(item);
                    }
                }
                Err(_) => self.note_opaque_macro(),
            }
            return;
        }
        if stream_hides_dollar_decl(stream) {
            self.note_opaque_macro();
            return;
        }
        if let Some(hit) = macro_contains_hidden_include(stream) {
            // A nested `include!("...")` inside a brace is parsed by the child
            // group. A `use` alias, a bare `include` ident, or `include!` in a
            // non-brace group has no declaration to follow, so it fails closed.
            let nested_bang = matches!(
                hit,
                super::architecture_hidden_include_scan::HiddenIncludeHit::Bang
            ) && parse_items;
            if !nested_bang {
                self.note_opaque_macro();
                return;
            }
        }
        for tree in stream.clone() {
            let proc_macro2::TokenTree::Group(group) = tree else {
                continue;
            };
            let parse_group = group.delimiter() == proc_macro2::Delimiter::Brace;
            self.consider_macro_stream(&group.stream(), parse_group);
        }
    }
}

impl<'ast> Visit<'ast> for DeclWalk {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let saved_test = self.test_only;
        let saved_key = self.current_key.clone();
        let saved_inline = self.inline_body;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        let mod_name = node.ident.unraw().to_string();
        if cfg_attr_sets_path(&node.attrs) {
            self.escapes.push(SourceEscape {
                parent_key: self.file_key.clone(),
                test_only: self.test_only,
                detail: format!("cfg_attr sets path on mod {mod_name}"),
            });
        }
        let path_lit = path_attr_literal(&node.attrs);
        if node.content.is_none() || path_lit.is_some() {
            let target = resolve_mod_file(&saved_key, &mod_name, path_lit.as_deref(), saved_inline);
            let rendered = path_lit
                .clone()
                .unwrap_or_else(|| format!("mod {mod_name}"));
            self.note_target(target, rendered);
        }
        if let Some((_, items)) = &node.content {
            self.current_key = if let Some(relative) = &path_lit {
                resolve_mod_file(&saved_key, &mod_name, Some(relative), saved_inline)
            } else {
                module_directory(&saved_key).join(format!("{mod_name}.rs"))
            };
            self.inline_body = true;
            for item in items {
                self.visit_item(item);
            }
            self.current_key = saved_key;
            self.inline_body = saved_inline;
        }
        self.test_only = saved_test;
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let saved = self.test_only;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        syn::visit::visit_item_fn(self, node);
        self.test_only = saved;
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        let saved = self.test_only;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        if use_tree_names_include(&node.tree) {
            self.escapes.push(SourceEscape {
                parent_key: self.file_key.clone(),
                test_only: self.test_only,
                detail: "use aliases include".to_string(),
            });
        }
        syn::visit::visit_item_use(self, node);
        self.test_only = saved;
    }

    fn visit_item_macro(&mut self, node: &'ast syn::ItemMacro) {
        let saved = self.test_only;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        syn::visit::visit_item_macro(self, node);
        self.test_only = saved;
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map(|segment| segment.ident.unraw().to_string())
            .unwrap_or_default();
        if name == "include" {
            self.note_include(&mac.tokens);
            return;
        }
        self.walk_macro_groups(&mac.tokens);
    }
}

fn plain_include_literal(tokens: &proc_macro2::TokenStream) -> Option<String> {
    let meaningful: Vec<_> = tokens
        .clone()
        .into_iter()
        .filter(
            |tree| !matches!(tree, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ','),
        )
        .collect();
    if meaningful.len() != 1 {
        return None;
    }
    let proc_macro2::TokenTree::Literal(lit) = &meaningful[0] else {
        return None;
    };
    let value = syn::parse_str::<syn::LitStr>(&lit.to_string())
        .ok()?
        .value();
    if value.is_empty() { None } else { Some(value) }
}

/// `concat!(env!("OUT_DIR"), <string literals>...)`, the generated-binding shape.
fn is_explicit_out_dir_include(tokens: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = tokens.clone().into_iter().collect();
    if trees.len() != 3 {
        return false;
    }
    let proc_macro2::TokenTree::Ident(name) = &trees[0] else {
        return false;
    };
    if name.unraw() != "concat" {
        return false;
    }
    let proc_macro2::TokenTree::Punct(bang) = &trees[1] else {
        return false;
    };
    if bang.as_char() != '!' {
        return false;
    }
    let proc_macro2::TokenTree::Group(group) = &trees[2] else {
        return false;
    };
    if group.delimiter() != proc_macro2::Delimiter::Parenthesis {
        return false;
    }
    out_dir_concat_args(&group.stream())
}

fn out_dir_concat_args(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    if trees.len() < 4 {
        return false;
    }
    let proc_macro2::TokenTree::Ident(env_name) = &trees[0] else {
        return false;
    };
    if env_name.unraw() != "env" {
        return false;
    }
    let proc_macro2::TokenTree::Punct(bang) = &trees[1] else {
        return false;
    };
    if bang.as_char() != '!' {
        return false;
    }
    let proc_macro2::TokenTree::Group(group) = &trees[2] else {
        return false;
    };
    if group.delimiter() != proc_macro2::Delimiter::Parenthesis {
        return false;
    }
    let inner: Vec<_> = group.stream().into_iter().collect();
    let Some(proc_macro2::TokenTree::Literal(lit)) = inner.first() else {
        return false;
    };
    if inner.len() != 1 {
        return false;
    }
    let Ok(text) = syn::parse_str::<syn::LitStr>(&lit.to_string()) else {
        return false;
    };
    if text.value() != "OUT_DIR" {
        return false;
    }
    let mut index = 3;
    let mut saw_literal = false;
    while index < trees.len() {
        let proc_macro2::TokenTree::Punct(comma) = &trees[index] else {
            return false;
        };
        if comma.as_char() != ',' {
            return false;
        }
        index += 1;
        if index == trees.len() {
            return saw_literal;
        }
        let proc_macro2::TokenTree::Literal(lit) = &trees[index] else {
            return false;
        };
        if syn::parse_str::<syn::LitStr>(&lit.to_string()).is_err() {
            return false;
        }
        saw_literal = true;
        index += 1;
    }
    saw_literal
}

fn stream_has_dollar(stream: &proc_macro2::TokenStream) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Punct(punct) => punct.as_char() == '$',
        proc_macro2::TokenTree::Group(group) => stream_has_dollar(&group.stream()),
        proc_macro2::TokenTree::Ident(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

fn flat_has_mod_item(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    trees.iter().enumerate().any(|(index, tree)| {
        let proc_macro2::TokenTree::Ident(ident) = tree else {
            return false;
        };
        if ident.unraw() != "mod" {
            return false;
        }
        !trees.get(index.wrapping_sub(1)).is_some_and(|previous| {
            matches!(previous, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':' || punct.as_char() == '.')
        })
    })
}

fn flat_has_include_bang(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    trees.iter().enumerate().any(|(index, tree)| {
        let proc_macro2::TokenTree::Ident(ident) = tree else {
            return false;
        };
        ident.unraw() == "include"
            && trees.get(index + 1).is_some_and(|next| {
                matches!(next, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '!')
            })
    })
}

fn stream_has_include_bang(stream: &proc_macro2::TokenStream) -> bool {
    flat_has_include_bang(stream)
        || stream.clone().into_iter().any(|tree| {
            matches!(tree, proc_macro2::TokenTree::Group(group) if stream_has_include_bang(&group.stream()))
        })
}

fn flat_has_path_attr(trees: &[proc_macro2::TokenTree]) -> bool {
    trees.iter().enumerate().any(|(index, tree)| {
        let proc_macro2::TokenTree::Punct(hash) = tree else {
            return false;
        };
        if hash.as_char() != '#' {
            return false;
        }
        let Some(proc_macro2::TokenTree::Group(group)) = trees.get(index + 1) else {
            return false;
        };
        if group.delimiter() != proc_macro2::Delimiter::Bracket {
            return false;
        }
        group_contains_ident(&group.stream(), "path")
    })
}

fn group_contains_ident(stream: &proc_macro2::TokenStream, name: &str) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => ident.unraw() == name,
        proc_macro2::TokenTree::Group(group) => group_contains_ident(&group.stream(), name),
        proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

fn stream_has_path_attr(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    flat_has_path_attr(&trees)
        || trees.iter().any(|tree| {
            matches!(tree, proc_macro2::TokenTree::Group(group) if stream_has_path_attr(&group.stream()))
        })
}

/// An out-of-line `mod name;` or `mod $name;`. `mod name { ... }` is inline
/// and stays exempt: a brace group at this level comes before the item's
/// semicolon.
fn flat_has_outline_mod(trees: &[proc_macro2::TokenTree]) -> bool {
    trees.iter().enumerate().any(|(index, tree)| {
        let proc_macro2::TokenTree::Ident(ident) = tree else {
            return false;
        };
        if ident.unraw() != "mod" {
            return false;
        }
        let preceded = trees.get(index.wrapping_sub(1)).is_some_and(|previous| {
            matches!(previous, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ':' || punct.as_char() == '.')
        });
        if preceded {
            return false;
        }
        for later in trees.iter().skip(index + 1) {
            match later {
                proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ';' => return true,
                proc_macro2::TokenTree::Group(group)
                    if group.delimiter() == proc_macro2::Delimiter::Brace =>
                {
                    return false;
                }
                _ => {}
            }
        }
        false
    })
}

fn stream_has_outline_mod(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    flat_has_outline_mod(&trees)
        || trees.iter().any(|tree| {
            matches!(tree, proc_macro2::TokenTree::Group(group) if stream_has_outline_mod(&group.stream()))
        })
}

fn flat_has_dollar(trees: &[proc_macro2::TokenTree]) -> bool {
    trees
        .iter()
        .any(|tree| matches!(tree, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '$'))
}

fn flat_hides_decl(trees: &[proc_macro2::TokenTree]) -> bool {
    let stream = proc_macro2::TokenStream::from_iter(trees.iter().cloned());
    flat_has_include_bang(&stream) || flat_has_path_attr(trees) || flat_has_outline_mod(trees)
}

/// A `$` and a hidden declaration fail closed only when one group contains
/// both. A matcher group that holds `$` does not hide an undollared sibling
/// brace, which is still parsed.
fn stream_hides_dollar_decl(stream: &proc_macro2::TokenStream) -> bool {
    let trees: Vec<_> = stream.clone().into_iter().collect();
    let flat_dollar = flat_has_dollar(&trees);
    let flat_danger = flat_hides_decl(&trees);
    if flat_dollar && flat_danger {
        return true;
    }
    let mut child_dollar = false;
    let mut child_danger = false;
    for tree in &trees {
        let proc_macro2::TokenTree::Group(group) = tree else {
            continue;
        };
        let child = group.stream();
        if stream_hides_dollar_decl(&child) {
            return true;
        }
        if stream_has_dollar(&child) {
            child_dollar = true;
        }
        if stream_has_include_bang(&child)
            || stream_has_path_attr(&child)
            || stream_has_outline_mod(&child)
        {
            child_danger = true;
        }
    }
    (flat_dollar && child_danger) || (flat_danger && child_dollar)
}

fn macro_contains_hidden_include(
    stream: &proc_macro2::TokenStream,
) -> Option<super::architecture_hidden_include_scan::HiddenIncludeHit> {
    let buffer = syn::buffer::TokenBuffer::new2(stream.clone());
    super::architecture_hidden_include_scan::hidden_include_hit(buffer.begin())
}

fn use_tree_names_include(tree: &syn::UseTree) -> bool {
    match tree {
        syn::UseTree::Path(path) => use_tree_names_include(&path.tree),
        syn::UseTree::Name(name) => name.ident.unraw() == "include",
        syn::UseTree::Rename(rename) => rename.ident.unraw() == "include",
        syn::UseTree::Glob(_) => false,
        syn::UseTree::Group(group) => group.items.iter().any(use_tree_names_include),
    }
}

struct DeclGraph {
    /// Workspace-relative files reachable from a crate root without a test gate.
    production: HashSet<String>,
    /// Files a crate-root walk can reach and the production walk cannot.
    /// The guard skips these and nothing else. A file no root reaches is scanned.
    test_only_skips: HashSet<String>,
    escapes: Vec<String>,
}

fn src_root_of(file: &ProductionSourceFile) -> PathBuf {
    Path::new(&file.relative)
        .components()
        .fold(file.path.clone(), |acc, _| {
            acc.parent().unwrap_or(acc.as_path()).to_path_buf()
        })
}

fn declaration_graph(files: &[ProductionSourceFile]) -> DeclGraph {
    let mut by_key: HashMap<PathBuf, String> = HashMap::new();
    for file in files {
        by_key.insert(
            normalize_lexical(file.path.clone()),
            file.workspace_relative(),
        );
    }
    let mut edges: HashMap<PathBuf, Vec<DeclEdge>> = HashMap::new();
    let mut raw_escapes = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file.path).unwrap_or_else(|error| {
            panic!("read {}: {error}", file.path.display());
        });
        let parsed = syn::parse_file(&source).unwrap_or_else(|error| {
            panic!("parse {}: {error}", file.path.display());
        });
        let key = normalize_lexical(file.path.clone());
        let mut walk = DeclWalk {
            current_key: key.clone(),
            file_key: key.clone(),
            src_root: normalize_lexical(src_root_of(file)),
            test_only: false,
            inline_body: false,
            edges: Vec::new(),
            escapes: Vec::new(),
        };
        walk.visit_file(&parsed);
        raw_escapes.append(&mut walk.escapes);
        edges.insert(key, walk.edges);
    }

    let roots: VecDeque<PathBuf> = files
        .iter()
        .filter(|file| is_declaration_root(&file.relative))
        .map(|file| normalize_lexical(file.path.clone()))
        .collect();

    let mut production: HashSet<PathBuf> = HashSet::new();
    let mut queue = roots.clone();
    while let Some(parent) = queue.pop_front() {
        if !production.insert(parent.clone()) {
            continue;
        }
        for edge in edges.get(&parent).into_iter().flatten() {
            if !edge.test_only {
                queue.push_back(edge.child_key.clone());
            }
        }
    }

    let mut test_reachable: HashSet<PathBuf> = HashSet::new();
    let mut queue = roots;
    while let Some(parent) = queue.pop_front() {
        if !test_reachable.insert(parent.clone()) {
            continue;
        }
        for edge in edges.get(&parent).into_iter().flatten() {
            queue.push_back(edge.child_key.clone());
        }
    }

    let mut test_only_skips = HashSet::new();
    for file in files {
        let key = normalize_lexical(file.path.clone());
        if test_reachable.contains(&key) && !production.contains(&key) {
            test_only_skips.insert(file.workspace_relative());
        }
    }

    let escapes = raw_escapes
        .into_iter()
        .filter(|escape| {
            if escape.test_only {
                return false;
            }
            if production.contains(&escape.parent_key) {
                return true;
            }
            // Proven test-only: the second walk reached it and production did not.
            if test_reachable.contains(&escape.parent_key) {
                return false;
            }
            // Unreached. A test-path file that no crate root names is not a
            // module (trybuild inputs live under `src/**/tests/`). It is still
            // scanned for canonicalize. An unreached file that is not a test
            // path fails closed: the graph missed a production file.
            by_key
                .get(&escape.parent_key)
                .is_none_or(|parent| !workspace_relative_is_test_path(parent))
        })
        .map(|escape| {
            let parent = by_key
                .get(&escape.parent_key)
                .map(String::as_str)
                .unwrap_or("<unknown>");
            format!("{parent}: {}", escape.detail)
        })
        .collect();

    let production = production
        .iter()
        .filter_map(|key| by_key.get(key).cloned())
        .collect();

    DeclGraph {
        production,
        test_only_skips,
        escapes,
    }
}

fn collect_rs_files(
    files: &mut Vec<ProductionSourceFile>,
    crate_dir: &str,
    src: &Path,
    dir: &Path,
) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|error| {
        panic!("read {}: {error}", dir.display());
    });
    for entry in entries {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            collect_rs_files(files, crate_dir, src, &path);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path
                .strip_prefix(src)
                .unwrap_or_else(|_| panic!("{} lives under {}", path.display(), src.display()))
                .to_string_lossy()
                .replace('\\', "/");
            files.push(ProductionSourceFile {
                crate_dir: crate_dir.to_owned(),
                path,
                relative,
            });
        }
    }
}

/// Every `*.rs` file under `crates/<product>/src`, skipping harness crates.
fn canonicalize_guard_files() -> Vec<ProductionSourceFile> {
    let crates = crates_dir();
    for name in EXCLUDED_CRATES {
        assert!(
            crates.join(name).is_dir(),
            "excluded crate {name} is missing under crates/; the exclusion is stale"
        );
    }
    let mut files = Vec::new();
    let entries = std::fs::read_dir(&crates).unwrap_or_else(|error| {
        panic!("read {}: {error}", crates.display());
    });
    for entry in entries {
        let path = entry.expect("crate entry").path();
        if !path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("crate directory name")
            .to_owned();
        if EXCLUDED_CRATES.contains(&name.as_str()) {
            continue;
        }
        let src = path.join("src");
        if src.is_dir() {
            collect_rs_files(&mut files, &name, &src, &src);
        }
    }
    files.sort_by_key(ProductionSourceFile::workspace_relative);
    files
}

#[test]
fn architecture_canonicalize_host_path_guard() {
    let files = canonicalize_guard_files();
    let graph = declaration_graph(&files);
    assert!(
        graph.escapes.is_empty(),
        "a #[path] or include! leaves src/ without a test gate:\n{}",
        graph.escapes.join("\n")
    );
    for (relative, reason, expected) in ALLOWED_EXCEPTIONS {
        assert!(
            !reason.is_empty(),
            "{relative} exemption has an empty reason"
        );
        assert!(
            files
                .iter()
                .any(|file| file.workspace_relative() == *relative),
            "exemption {relative} is outside the product-crate walk"
        );
        let path = crates_dir().join(relative);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read exempted {relative}: {error}"));
        let hits = raw_canonicalize_violations(&source)
            .unwrap_or_else(|error| panic!("parse exempted {relative}: {error}"));
        assert_eq!(
            hits, *expected,
            "exemption {relative} hit list changed ({reason})"
        );
    }

    let mut saw_seam_owner = false;
    let mut unexpected = Vec::new();
    let mut scanned_test_paths = Vec::new();

    for file in files {
        let relative = file.workspace_relative();
        if graph.test_only_skips.contains(&relative) {
            continue;
        }
        if file.is_test_path() {
            scanned_test_paths.push(relative.clone());
        }
        if relative == SEAM_OWNER_SUFFIX {
            saw_seam_owner = true;
            continue;
        }
        if ALLOWED_EXCEPTIONS
            .iter()
            .any(|(allowed, ..)| relative == *allowed)
        {
            continue;
        }

        let source = std::fs::read_to_string(&file.path).unwrap_or_else(|error| {
            panic!("read {}: {error}", file.path.display());
        });
        if !source.contains("canonicalize") {
            continue;
        }
        let hits = raw_canonicalize_violations(&source).unwrap_or_else(|error| {
            panic!("parse {relative}: {error}");
        });
        for hit in hits {
            unexpected.push(format!("{relative}: {hit}"));
        }
    }

    assert!(
        saw_seam_owner,
        "guard did not visit seam owner {SEAM_OWNER_SUFFIX}"
    );
    for required in [
        "neovm-core/src/emacs_core/tests/compat_regressions/mod.rs",
        "neovm-value/src/tagged/gc/mutator_registration/restricted_lisp/test_support.rs",
        // Cargo bin roots. `src/bin/<name>/main.rs` is not `src/main.rs`, and its
        // children live beside `main.rs`.
        "neomacs/src/bin/cmdproxy/main.rs",
        "neomacs/src/bin/runneomacs/main.rs",
        // `std::cfg_select!` arms in the video platform module are real items.
        "neomacs-video/src/platform/windows.rs",
        "neomacs-video/src/platform/linux/mod.rs",
    ] {
        assert!(
            graph.production.contains(required),
            "path-named production module {required} is not reachable from a crate root"
        );
        assert!(
            !graph.test_only_skips.contains(required),
            "path-named production module {required} was skipped; declaring mod is not cfg(test)"
        );
    }
    for required in [
        "neovm-core/src/emacs_core/tests/compat_regressions/mod.rs",
        "neovm-value/src/tagged/gc/mutator_registration/restricted_lisp/test_support.rs",
    ] {
        assert!(
            scanned_test_paths.iter().any(|path| path == required),
            "path-named production module {required} was skipped; declaring mod is not cfg(test)"
        );
    }
    assert!(
        unexpected.is_empty(),
        "production code must call neovm_value::system_vocab::host_path::canonicalize_host_path instead of raw canonicalize:\n{}",
        unexpected.join("\n")
    );
}

fn graph_from_sources(crate_dir: &str, sources: &[(&str, &str)]) -> DeclGraph {
    let directory =
        neomacs_test_env::TestScratchDir::new("canonicalize-decl-graph").expect("temp crate");
    let src = directory.path().join("src");
    let mut files = Vec::new();
    for (relative, body) in sources {
        // A loop variable is not a path literal. The absolute constructor is
        // required: the scratch-owner index only accepts a nested-block
        // `RelativeTestPath::new` when the path is crate-absolute.
        let child = ::neomacs_test_env::RelativeTestPath::new(relative).expect("relative module");
        let path = src.join(&child);
        let parent = path.parent().expect("module parent");
        std::fs::create_dir_all(parent).expect("create module directory");
        std::fs::write(&path, body).expect("write module");
        files.push(ProductionSourceFile {
            crate_dir: crate_dir.to_owned(),
            path,
            relative: (*relative).to_owned(),
        });
    }
    declaration_graph(&files)
}

/// Generated shapes from the r4 and r6 probes. The trees exist only in the
/// test process.
#[test]
fn architecture_canonicalize_declaration_graph_probes() {
    let p1 = graph_from_sources(
        "p1",
        &[
            (
                "bin/cmdproxy/main.rs",
                "#[path = \"tests/zz_probe1.rs\"]\nmod zz_probe1;\nfn main() {}\n",
            ),
            (
                "bin/cmdproxy/tests/zz_probe1.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        p1.production.contains("p1/src/bin/cmdproxy/main.rs"),
        "bin/<name>/main.rs is a crate root"
    );
    assert!(
        p1.production
            .contains("p1/src/bin/cmdproxy/tests/zz_probe1.rs"),
        "ungated #[path] under cmdproxy is production: {:?}",
        p1.production
    );
    assert!(
        !p1.test_only_skips
            .iter()
            .any(|path| path.ends_with("zz_probe1.rs")),
        "P1 was skipped: {:?}",
        p1.test_only_skips
    );

    let p7 = graph_from_sources(
        "p7",
        &[
            ("bin/tool/main.rs", "mod helper;\nfn main() {}\n"),
            ("bin/tool/helper.rs", "pub mod test_support;\n"),
            (
                "bin/tool/helper/test_support.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        p7.production
            .contains("p7/src/bin/tool/helper/test_support.rs"),
        "ungated test_support under a bin helper is production: prod={:?} skipped={:?}",
        p7.production,
        p7.test_only_skips
    );
    assert!(
        !p7.test_only_skips
            .iter()
            .any(|path| path.ends_with("test_support.rs")),
        "P7 was skipped: {:?}",
        p7.test_only_skips
    );

    let p9 = graph_from_sources(
        "p9",
        &[
            ("lib.rs", "pub mod a { pub mod b; }\n"),
            ("a/b.rs", "pub mod test_helpers;\n"),
            (
                "a/b/test_helpers.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        p9.production.contains("p9/src/a/b.rs"),
        "inline `mod a {{ mod b; }}` must reach a/b.rs: {:?}",
        p9.production
    );
    assert!(
        p9.production.contains("p9/src/a/b/test_helpers.rs"),
        "ungated test_helpers under an inline module is production: {:?}",
        p9.production
    );
    assert!(
        !p9.test_only_skips
            .iter()
            .any(|path| path.ends_with("test_helpers.rs")),
        "P9 was skipped: {:?}",
        p9.test_only_skips
    );

    let p3 = graph_from_sources(
        "p3",
        &[(
            "lib.rs",
            "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/outside/p3.rs\"));\n",
        )],
    );
    assert!(
        p3.escapes
            .iter()
            .any(|escape| escape.contains("non-literal")),
        "P3 concat!(env!(CARGO_MANIFEST_DIR)) must fail closed: {:?}",
        p3.escapes
    );

    let out_dir = graph_from_sources(
        "out_dir",
        &[(
            "lib.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
        )],
    );
    assert!(
        out_dir.escapes.is_empty(),
        "concat!(env!(OUT_DIR), ...) is a generated binding: {:?}",
        out_dir.escapes
    );

    let p8 = graph_from_sources(
        "p8",
        &[
            (
                "lib.rs",
                "#[cfg_attr(not(test), path = \"tests/p8.rs\")]\nmod p8;\n\
                 #[cfg(test)]\n#[path = \"tests/p8.rs\"]\nmod p8_tests;\n",
            ),
            (
                "tests/p8.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        p8.escapes.iter().any(|escape| escape.contains("cfg_attr")),
        "cfg_attr path must fail closed: {:?}",
        p8.escapes
    );

    let missed = graph_from_sources(
        "missed",
        &[
            ("lib.rs", "fn lib() {}\n"),
            (
                "helper.rs",
                "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/outside.rs\"));\n",
            ),
        ],
    );
    assert!(
        missed
            .escapes
            .iter()
            .any(|escape| escape.contains("non-literal")),
        "an unreached non-test file must fail closed: {:?}",
        missed.escapes
    );

    let gated = graph_from_sources(
        "gated",
        &[
            ("lib.rs", "#[cfg(test)]\nmod helper;\n"),
            (
                "helper.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        gated.test_only_skips.contains("gated/src/helper.rs"),
        "cfg(test) module is proven test-only: skipped={:?} prod={:?}",
        gated.test_only_skips,
        gated.production
    );
    assert!(!gated.production.contains("gated/src/helper.rs"));

    let orphan = graph_from_sources(
        "orphan",
        &[
            ("lib.rs", "fn lib() {}\n"),
            (
                "tests/orphan.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        !orphan
            .test_only_skips
            .iter()
            .any(|path| path.ends_with("orphan.rs")),
        "a file reached from no root stays scanned: {:?}",
        orphan.test_only_skips
    );

    let f1 = graph_from_sources(
        "f1",
        &[(
            "lib.rs",
            "macro_rules! wrap {\n($($t:tt)*) => { $($t)* }\n}\n\
             wrap! { #[path = \"../outside/f1.rs\"] mod f1; }\n",
        )],
    );
    assert!(
        f1.escapes.iter().any(|escape| escape.contains("f1.rs")),
        "top-level macro tokens must see #[path]: {:?}",
        f1.escapes
    );

    let f2 = graph_from_sources(
        "f2",
        &[(
            "lib.rs",
            "macro_rules! wrap {\n($($t:tt)*) => { $($t)* }\n}\n\
             wrap! { include!(\"../outside/f2.rs\"); }\n",
        )],
    );
    assert!(
        f2.escapes.iter().any(|escape| escape.contains("f2.rs")),
        "top-level macro tokens must see include!: {:?}",
        f2.escapes
    );

    let f3 = graph_from_sources(
        "f3",
        &[(
            "lib.rs",
            "macro_rules! inc_lit {\n($p:literal) => { include!($p); }\n}\n\
             inc_lit!(\"../outside/f3.rs\");\n",
        )],
    );
    assert!(
        f3.escapes
            .iter()
            .any(|escape| escape.contains("macro hides")),
        "$ template include! must fail closed: {:?}",
        f3.escapes
    );

    let f8 = graph_from_sources(
        "f8",
        &[
            (
                "lib.rs",
                "pub mod inl8 {\n#[path = \"test_f8.rs\"]\npub mod f8;\n}\n\
                 #[cfg(test)]\n#[path = \"inl8/test_f8.rs\"]\nmod f8_t;\n",
            ),
            (
                "inl8/test_f8.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        f8.production.contains("f8/src/inl8/test_f8.rs"),
        "#[path] inside an inline module resolves from the module directory: prod={:?} skipped={:?} escapes={:?}",
        f8.production,
        f8.test_only_skips,
        f8.escapes
    );
    assert!(
        !f8.test_only_skips
            .iter()
            .any(|path| path.ends_with("test_f8.rs")),
        "F8 was skipped via the cfg(test) decoy: {:?}",
        f8.test_only_skips
    );
    assert!(
        f8.escapes.is_empty(),
        "F8 must resolve inside src/: {:?}",
        f8.escapes
    );

    let f11 = graph_from_sources(
        "f11",
        &[(
            "lib.rs",
            "use core::include as load;\nload!(\"../outside/f11.rs\");\n",
        )],
    );
    assert!(
        f11.escapes
            .iter()
            .any(|escape| escape.contains("aliases include")),
        "a use alias of include must fail closed: {:?}",
        f11.escapes
    );

    let g3 = graph_from_sources(
        "g3",
        &[(
            "a.rs",
            "pub mod inline { include!(\"../outside/g3.rs\"); }\n",
        )],
    );
    assert!(
        g3.escapes.iter().any(|escape| escape.contains("g3.rs")),
        "include! inside an inline module is relative to the source file: {:?}",
        g3.escapes
    );
    assert!(
        g3.escapes
            .iter()
            .any(|escape| escape.starts_with("g3/src/a.rs:")),
        "an inline-module escape names the source file: {:?}",
        g3.escapes
    );

    let g3b = graph_from_sources(
        "g3b",
        &[(
            "lib.rs",
            "mod x3 { mod y3 { include!(\"../outside/g3b.rs\"); } }\n",
        )],
    );
    assert!(
        g3b.escapes.iter().any(|escape| escape.contains("g3b.rs")),
        "include! inside a nested inline module is relative to the source file: {:?}",
        g3b.escapes
    );
    assert!(
        g3b.escapes
            .iter()
            .any(|escape| escape.starts_with("g3b/src/lib.rs:")),
        "a nested inline-module escape names the source file: {:?}",
        g3b.escapes
    );

    let g3_test_only = graph_from_sources(
        "g3t",
        &[
            ("lib.rs", "#[cfg(test)]\nmod tests;\n"),
            (
                "tests.rs",
                "pub mod inline { include!(\"../outside/g3t.rs\"); }\n",
            ),
        ],
    );
    assert!(
        g3_test_only
            .escapes
            .iter()
            .all(|escape| !escape.contains("g3t.rs")),
        "an inline include in a test-only file is not a production escape: {:?}",
        g3_test_only.escapes
    );

    let g4 = graph_from_sources(
        "g4",
        &[(
            "lib.rs",
            "macro_rules! g4 {\n($v:vis) => { #[cfg_attr(all(), path = \"../outside/g4.rs\")] $v mod g4m; }\n}\n\
             g4!(pub);\n",
        )],
    );
    assert!(
        g4.escapes
            .iter()
            .any(|escape| escape.contains("macro hides")),
        "a dollar template with path inside cfg_attr must fail closed: {:?}",
        g4.escapes
    );

    let g5 = graph_from_sources(
        "g5",
        &[
            (
                "lib.rs",
                "macro_rules! g5 {\n($v:vis) => { $v mod test_g5; }\n}\n\
                 g5!(pub);\n\
                 #[cfg(test)]\n#[path = \"test_g5.rs\"]\nmod g5_t;\n",
            ),
            (
                "test_g5.rs",
                "fn hit() { let _ = std::path::Path::new(\".\").canonicalize(); }\n",
            ),
        ],
    );
    assert!(
        g5.escapes
            .iter()
            .any(|escape| escape.contains("macro hides")),
        "a dollar template with an out-of-line mod must fail closed: {:?}",
        g5.escapes
    );
}
