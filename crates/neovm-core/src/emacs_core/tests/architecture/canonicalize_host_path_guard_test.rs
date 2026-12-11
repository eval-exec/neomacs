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
//! tooling; they do not feed a path into Lisp. `include!(concat!(env!("OUT_DIR"),
//! ...))` is a generated binding, not a sibling source file, so it is not an
//! escape. A `#[path]` or `include!("...")` that resolves outside `src/`
//! without a `cfg(test)` / `test-support` gate fails this guard.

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
/// `mod.rs` and a crate root (`src/lib.rs`, `src/main.rs`) keep children in
/// the same directory. Every other file keeps them in a directory named
/// after its stem. `src/bin/<name>.rs` is a crate root whose children live
/// in `src/bin/<name>/`, which is the stem rule, so it stays on that path.
fn module_directory(current_file: &Path) -> PathBuf {
    let dir = current_file.parent().unwrap_or(current_file).to_path_buf();
    let name = current_file.file_name().and_then(|name| name.to_str());
    let crate_root = name.is_some_and(|name| name == "lib.rs" || name == "main.rs")
        && dir.file_name().is_some_and(|parent| parent == "src");
    if name.is_some_and(|name| name == "mod.rs") || crate_root {
        return dir;
    }
    let mut beside = dir;
    if let Some(stem) = current_file.file_stem() {
        beside.push(stem);
    }
    beside
}

fn resolve_mod_file(current_file: &Path, mod_name: &str, path_lit: Option<&str>) -> PathBuf {
    let dir = current_file.parent().unwrap_or(current_file);
    if let Some(relative) = path_lit {
        return normalize_lexical(dir.join(relative));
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
    src_root: PathBuf,
    test_only: bool,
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
            parent_key: self.current_key.clone(),
            test_only: self.test_only,
            detail: rendered,
        });
    }
}

impl<'ast> Visit<'ast> for DeclWalk {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let saved = self.test_only;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        let path_lit = path_attr_literal(&node.attrs);
        if node.content.is_none() || path_lit.is_some() {
            let target = resolve_mod_file(
                &self.current_key,
                &node.ident.to_string(),
                path_lit.as_deref(),
            );
            let rendered = path_lit.unwrap_or_else(|| format!("mod {}", node.ident));
            self.note_target(target, rendered);
        }
        syn::visit::visit_item_mod(self, node);
        self.test_only = saved;
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let saved = self.test_only;
        if attrs_are_test_only(&node.attrs) {
            self.test_only = true;
        }
        syn::visit::visit_item_fn(self, node);
        self.test_only = saved;
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let is_include = mac
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "include");
        if is_include {
            if let Some(proc_macro2::TokenTree::Literal(lit)) =
                mac.tokens.clone().into_iter().next()
            {
                let text = lit.to_string();
                let relative = text.trim().trim_matches('"');
                if !relative.is_empty() && !relative.contains("OUT_DIR") {
                    let dir = self.current_key.parent().unwrap_or(&self.current_key);
                    self.note_target(dir.join(relative), format!("include!(\"{relative}\")"));
                }
            }
        }
        syn::visit::visit_macro(self, mac);
    }
}

struct DeclGraph {
    /// Workspace-relative files reachable from a crate root without a test gate.
    production: HashSet<String>,
    /// Workspace-relative files that are `is_test_path` and reached only
    /// through a test gate. Those are the only path-named files the guard skips.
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
    let mut declared: HashSet<PathBuf> = HashSet::new();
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
            src_root: normalize_lexical(src_root_of(file)),
            test_only: false,
            edges: Vec::new(),
            escapes: Vec::new(),
        };
        walk.visit_file(&parsed);
        for edge in &walk.edges {
            declared.insert(edge.child_key.clone());
        }
        raw_escapes.append(&mut walk.escapes);
        edges.insert(key, walk.edges);
    }

    let mut production: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<PathBuf> = files
        .iter()
        .filter(|file| {
            file.relative == "lib.rs"
                || file.relative == "main.rs"
                || (file.relative.starts_with("bin/") && !file.relative[4..].contains('/'))
        })
        .map(|file| normalize_lexical(file.path.clone()))
        .collect();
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

    let mut test_only_skips = HashSet::new();
    for file in files {
        if !file.is_test_path() {
            continue;
        }
        let key = normalize_lexical(file.path.clone());
        if production.contains(&key) || !declared.contains(&key) {
            continue;
        }
        test_only_skips.insert(file.workspace_relative());
    }

    let escapes = raw_escapes
        .into_iter()
        .filter(|escape| production.contains(&escape.parent_key) && !escape.test_only)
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
        if file.is_test_path() {
            if graph.test_only_skips.contains(&relative) {
                continue;
            }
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
    ] {
        assert!(
            graph.production.contains(required),
            "path-named production module {required} is not reachable from a crate root"
        );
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
