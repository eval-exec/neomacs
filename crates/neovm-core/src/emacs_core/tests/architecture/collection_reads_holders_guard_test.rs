//! Architecture guard (Step 11 P3 M2 / r3 N2): transitively enumerate every
//! production struct/enum field, type alias, and `use ... as ...` rename in the
//! workspace that owns a `CollectionReads` observation certificate (directly or
//! through any certificate-bearing wrapper such as `Rc<CachedWordWrapPolicy>`,
//! `CursorSourceDependencies`, `StoredRows`, `scroll_coverage::Capture`, etc.),
//! AND structurally verify via AST that every root container's release/kill
//! method clears every certificate-bearing field it owns.
//!
//! Because `prepare_reference_free_transfer()` -> `detach_source_observations()`
//! requires `CertificateAvailability::Idle`, every long-lived holder of an owned
//! `CollectionReads` certificate MUST be released by
//! `Context::release_observation_certificates_for_era_transition()` /
//! `release_observation_certificates_for_era_teardown()` (and `Buffer::mark_killed_after_local_reset()`
//! for killed buffers).
//!
//! Failing closed:
//! - Any new direct OR transitive field owning a certificate-bearing type fails
//!   until audited and wired into the release path.
//! - Any unallowlisted `type Alias = ...` or `use ... as Alias;` touching a
//!   certificate-bearing type fails closed so aliases/renames cannot bypass the
//!   guard.
//! - Any certificate-bearing field added to `LayoutEngine`, `WindowLayoutQueryEngine`,
//!   `RedisplayRuntime`, `Buffer`, or `BufferStorage` fails the release-site
//!   AST check unless the corresponding release/kill method semantically clears
//!   or delegates release of that field (L1: mere field reads such as
//!   `self.field.len()` or `store_word_wrap_policy_cache(Some(...))` fail).
//!
//! Known inherent AST-level limits (L2):
//! - Type erasure via `dyn Trait` / `impl Trait` (for example `Box<dyn Any>`):
//!   erased trait objects do not carry nominal type paths in the AST.
//! - `static` items and thread-local macro bodies are not visited (for example,
//!   `cursor_source_dependencies.rs`'s `ACTIVE` thread-local is a scoped
//!   capture, not a retained cache).
//! - Unimported non-unique type aliases across distinct files in the same crate
//!   cannot be disambiguated purely syntactically without full rustc name
//!   resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use syn::visit::Visit;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("neovm-core sits under <workspace>/crates/neovm-core")
        .to_path_buf()
}

fn collect_production_rs_files(dir: &Path, root: &Path, out: &mut Vec<(String, String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            collect_production_rs_files(&path, root, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if fname.ends_with("_test.rs") || fname.ends_with("_tests.rs") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .expect("file under workspace root")
                .to_string_lossy()
                .replace('\\', "/");
            let crate_name = rel
                .strip_prefix("crates/")
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("")
                .to_string();
            out.push((rel, crate_name, path));
        }
    }
}

fn workspace_production_source_files() -> Vec<(String, String, PathBuf)> {
    let root = workspace_root();
    let crates_dir = root.join("crates");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", crates_dir.display()))
        .flatten()
    {
        let src_dir = entry.path().join("src");
        if src_dir.is_dir() {
            collect_production_rs_files(&src_dir, &root, &mut out);
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Parse `[dependencies]` / `[target.*.dependencies]` (excluding
/// `[dev-dependencies]` and `[build-dependencies]`) from every
/// `crates/*/Cargo.toml` to compute the exact transitive workspace crate
/// dependency graph: `deps[u]` contains every workspace crate `d` that `u`
/// depends on (directly or transitively), plus `u` itself.
fn workspace_crate_reachability(root: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let crates_dir = root.join("crates");
    let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", crates_dir.display()))
        .flatten()
    {
        let cargo_toml = entry.path().join("Cargo.toml");
        if !cargo_toml.is_file() {
            continue;
        }
        let crate_name = entry.file_name().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&cargo_toml)
            .unwrap_or_else(|err| panic!("read {}: {err}", cargo_toml.display()));
        let mut in_deps = false;
        let mut active_table_dep: Option<String> = None;
        let deps = direct.entry(crate_name.clone()).or_default();
        deps.insert(crate_name);
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let header = line[1..line.len() - 1].trim();
                in_deps = header == "dependencies"
                    || (header.starts_with("target.") && header.ends_with(".dependencies"));
                active_table_dep = if let Some(rest) = header.strip_prefix("dependencies.") {
                    Some(rest.split('.').next().unwrap_or("").trim().to_string())
                } else if header.starts_with("target.") {
                    header
                        .split_once(".dependencies.")
                        .map(|(_, rest)| rest.split('.').next().unwrap_or("").trim().to_string())
                } else {
                    None
                };
                if let Some(dep) = &active_table_dep
                    && !dep.is_empty()
                {
                    deps.insert(dep.clone());
                }
                continue;
            }
            if active_table_dep.is_some() {
                if let Some((lhs, rhs)) = line.split_once('=')
                    && lhs.trim() == "package"
                {
                    let pkg = rhs.trim().trim_matches('"').trim_matches('\'');
                    if !pkg.is_empty() {
                        deps.insert(pkg.to_string());
                    }
                }
                continue;
            }
            if !in_deps {
                continue;
            }
            if let Some((lhs, rhs)) = line.split_once('=') {
                let dep = lhs.trim().split('.').next().unwrap_or("").trim();
                if !dep.is_empty() {
                    deps.insert(dep.to_string());
                }
                // Handle inline `foo = { package = "actual-crate", ... }`.
                if let Some((_, after_pkg)) = rhs.split_once("package") {
                    let after_eq = after_pkg.trim_start().strip_prefix('=');
                    if let Some(val) = after_eq {
                        let pkg = val
                            .trim_start()
                            .split([',', '}'])
                            .next()
                            .unwrap_or("")
                            .trim()
                            .trim_matches('"')
                            .trim_matches('\'');
                        if !pkg.is_empty() {
                            deps.insert(pkg.to_string());
                        }
                    }
                }
            }
        }
    }
    let known: BTreeSet<String> = direct.keys().cloned().collect();
    for deps in direct.values_mut() {
        deps.retain(|d| known.contains(d));
    }
    // Transitive closure.
    let mut reach = direct;
    loop {
        let mut changed = false;
        let snapshot = reach.clone();
        for deps in reach.values_mut() {
            let current: Vec<String> = deps.iter().cloned().collect();
            for d in current {
                if let Some(sub) = snapshot.get(&d) {
                    for s in sub {
                        changed |= deps.insert(s.clone());
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    reach
}

fn crate_can_see_def_crate(
    reach: &BTreeMap<String, BTreeSet<String>>,
    user_crate: &str,
    def_crate: &str,
) -> bool {
    if user_crate == def_crate {
        return true;
    }
    reach
        .get(user_crate)
        .map_or(true, |deps| deps.contains(def_crate))
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut found_test = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                found_test = true;
            }
            Ok(())
        });
        found_test
    })
}

/// Extract all nominal type paths owned by `ty` (skipping `&T`, `*const T`,
/// `*mut T`, and bare `fn(...)` pointers, while descending through generic
/// arguments, tuples, arrays, slices, and parens).
fn collect_owned_type_paths(ty: &syn::Type, out: &mut Vec<Vec<String>>) {
    match ty {
        syn::Type::Reference(_) | syn::Type::Ptr(_) => {}
        syn::Type::Path(type_path) => {
            if let Some(qself) = &type_path.qself {
                collect_owned_type_paths(&qself.ty, out);
            }
            let segs: Vec<String> = type_path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            if !segs.is_empty() {
                out.push(segs);
            }
            for seg in &type_path.path.segments {
                match &seg.arguments {
                    syn::PathArguments::AngleBracketed(args) => {
                        for arg in &args.args {
                            match arg {
                                syn::GenericArgument::Type(inner) => {
                                    collect_owned_type_paths(inner, out);
                                }
                                syn::GenericArgument::AssocType(assoc) => {
                                    collect_owned_type_paths(&assoc.ty, out);
                                }
                                _ => {}
                            }
                        }
                    }
                    syn::PathArguments::Parenthesized(args) => {
                        for input in &args.inputs {
                            collect_owned_type_paths(&input.ty, out);
                        }
                        if let syn::ReturnType::Type(_, ret) = &args.output {
                            collect_owned_type_paths(ret, out);
                        }
                    }
                    syn::PathArguments::None => {}
                }
            }
        }
        syn::Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_owned_type_paths(elem, out);
            }
        }
        syn::Type::Array(array) => collect_owned_type_paths(&array.elem, out),
        syn::Type::Slice(slice) => collect_owned_type_paths(&slice.elem, out),
        syn::Type::Group(group) => collect_owned_type_paths(&group.elem, out),
        syn::Type::Paren(paren) => collect_owned_type_paths(&paren.elem, out),
        _ => {}
    }
}

#[derive(Clone, Debug)]
struct FieldDef {
    file: String,
    crate_name: String,
    /// Struct or enum name (without variant) — propagated into `cert_types`.
    type_name: String,
    /// Struct name or `Enum::Variant` — recorded in the audited inventory.
    owner_label: String,
    field_name: String,
    owned_paths: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
struct TypeAliasDef {
    file: String,
    crate_name: String,
    alias_name: String,
    owned_paths: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
struct UseRenameDef {
    file: String,
    crate_name: String,
    orig_ident: String,
    alias_ident: String,
}

struct FileInventoryVisitor {
    file: String,
    crate_name: String,
    fields: Vec<FieldDef>,
    aliases: Vec<TypeAliasDef>,
    renames: Vec<UseRenameDef>,
    /// All `use` path segments appearing in this file, used to check whether a
    /// short ambiguous name from another file in the same crate is imported.
    imported_idents: BTreeSet<String>,
    defined_types: BTreeSet<String>,
}

impl FileInventoryVisitor {
    fn collect_use_tree(&mut self, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(p) => self.collect_use_tree(&p.tree),
            syn::UseTree::Name(n) => {
                self.imported_idents.insert(n.ident.to_string());
            }
            syn::UseTree::Rename(r) => {
                let orig = r.ident.to_string();
                let alias = r.rename.to_string();
                self.imported_idents.insert(orig.clone());
                self.imported_idents.insert(alias.clone());
                self.renames.push(UseRenameDef {
                    file: self.file.clone(),
                    crate_name: self.crate_name.clone(),
                    orig_ident: orig,
                    alias_ident: alias,
                });
            }
            syn::UseTree::Glob(_) => {
                self.imported_idents.insert("*".to_string());
            }
            syn::UseTree::Group(g) => {
                for item in &g.items {
                    self.collect_use_tree(item);
                }
            }
        }
    }

    fn record_fields(&mut self, type_name: &str, owner_label: &str, fields: &syn::Fields) {
        for (idx, field) in fields.iter().enumerate() {
            if is_cfg_test(&field.attrs) {
                continue;
            }
            let mut owned_paths = Vec::new();
            collect_owned_type_paths(&field.ty, &mut owned_paths);
            if owned_paths.is_empty() {
                continue;
            }
            let field_name = field
                .ident
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| idx.to_string());
            self.fields.push(FieldDef {
                file: self.file.clone(),
                crate_name: self.crate_name.clone(),
                type_name: type_name.to_string(),
                owner_label: owner_label.to_string(),
                field_name,
                owned_paths,
            });
        }
    }
}

impl<'ast> Visit<'ast> for FileInventoryVisitor {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_fn(self, node);
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        self.collect_use_tree(&node.tree);
    }

    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        let mut owned_paths = Vec::new();
        collect_owned_type_paths(&node.ty, &mut owned_paths);
        self.aliases.push(TypeAliasDef {
            file: self.file.clone(),
            crate_name: self.crate_name.clone(),
            alias_name: node.ident.to_string(),
            owned_paths,
        });
    }

    fn visit_item_struct(&mut self, node: &'ast syn::ItemStruct) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        let name = node.ident.to_string();
        self.defined_types.insert(name.clone());
        self.record_fields(&name, &name, &node.fields);
        syn::visit::visit_item_struct(self, node);
    }

    fn visit_item_enum(&mut self, node: &'ast syn::ItemEnum) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        let enum_name = node.ident.to_string();
        self.defined_types.insert(enum_name.clone());
        for variant in &node.variants {
            if is_cfg_test(&variant.attrs) {
                continue;
            }
            let owner = format!("{enum_name}::{}", variant.ident);
            self.record_fields(&enum_name, &owner, &variant.fields);
        }
        syn::visit::visit_item_enum(self, node);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CertType {
    crate_name: String,
    def_file: String,
    mod_stem: String,
    ident: String,
}

fn mod_stem_of(file: &str) -> String {
    let fname = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if fname == "mod" || fname == "lib" {
        Path::new(file)
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(fname)
            .to_string()
    } else {
        fname.to_string()
    }
}

/// Top-level session / root containers where certificate ownership terminates:
/// their fields ARE checked and audited (and verified against their release
/// methods), while we stop propagating above `BufferManager` and
/// `RedisplayRuntime` so unrelated evaluator/frontend structs that merely hold
/// `Context` or `EditState` are not noise-listed.
const PROPAGATION_STOP_TYPES: &[(&str, &str)] = &[
    ("neovm-edit", "BufferStorage"),
    ("neovm-edit", "BufferManager"),
    ("neomacs-display-runtime", "RedisplayRuntime"),
];

fn path_matches_cert_type(
    reach: &BTreeMap<String, BTreeSet<String>>,
    path: &[String],
    use_file: &str,
    use_crate: &str,
    cert: &CertType,
    global_def_counts: &BTreeMap<String, usize>,
    file_imports: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    let Some(last) = path.last() else {
        return false;
    };
    if last != &cert.ident {
        return false;
    }
    if !crate_can_see_def_crate(reach, use_crate, &cert.crate_name) {
        return false;
    }
    if use_file == cert.def_file {
        return true;
    }
    // Qualified path (e.g., `scroll_coverage::Capture`, `query_cache::Payload`,
    // `super::StoredRows`, `crate::...::CollectionReads`).
    if path.len() >= 2 {
        let qualifier = &path[path.len() - 2];
        if qualifier == &cert.mod_stem
            || qualifier == "super"
            || qualifier == "self"
            || qualifier == "crate"
            || qualifier == &cert.crate_name.replace('-', "_")
        {
            return true;
        }
        // If `cert.ident` is globally unique across all workspace structs/enums
        // (e.g. `CollectionReads`, `CachedWordWrapPolicy`, `StoredRows`,
        // `CursorSourceDependencies`), any qualified path ending in it matches
        // (fail-closed across re-exports).
        if global_def_counts.get(&cert.ident).copied().unwrap_or(0) <= 1 {
            return true;
        }
        return false;
    }
    // Unqualified single-segment path (`Foo`):
    // Match if `cert.ident` is unique across the workspace OR imported in this file
    // (including glob imports) AND not shadowed by a local definition of the same
    // name in a different file when multiple definitions exist.
    if global_def_counts.get(&cert.ident).copied().unwrap_or(0) <= 1 {
        return true;
    }
    file_imports
        .get(use_file)
        .is_some_and(|imps| imps.contains(&cert.ident) || imps.contains("*"))
}

struct ClosureResult {
    holders: BTreeSet<(String, String, String)>,
    aliases: BTreeSet<(String, String)>,
    renames: BTreeSet<(String, String, String)>,
    cert_types: BTreeSet<CertType>,
    global_def_counts: BTreeMap<String, usize>,
    file_imports: BTreeMap<String, BTreeSet<String>>,
    reach: BTreeMap<String, BTreeSet<String>>,
}

fn compute_transitive_collection_reads_closure() -> ClosureResult {
    let root = workspace_root();
    let reach = workspace_crate_reachability(&root);
    let files = workspace_production_source_files();
    let mut all_fields = Vec::new();
    let mut all_aliases = Vec::new();
    let mut all_renames = Vec::new();
    let mut global_def_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut file_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (relative, crate_name, path) in &files {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        let parsed = syn::parse_file(&text).unwrap_or_else(|err| panic!("parse {relative}: {err}"));
        let mut visitor = FileInventoryVisitor {
            file: relative.clone(),
            crate_name: crate_name.clone(),
            fields: Vec::new(),
            aliases: Vec::new(),
            renames: Vec::new(),
            imported_idents: BTreeSet::new(),
            defined_types: BTreeSet::new(),
        };
        visitor.visit_file(&parsed);
        for ty in visitor.defined_types {
            *global_def_counts.entry(ty).or_insert(0) += 1;
        }
        file_imports.insert(relative.clone(), visitor.imported_idents);
        all_fields.extend(visitor.fields);
        all_aliases.extend(visitor.aliases);
        all_renames.extend(visitor.renames);
    }

    let mut cert_types: BTreeSet<CertType> = BTreeSet::new();
    cert_types.insert(CertType {
        crate_name: "neovm-value".to_string(),
        def_file: "crates/neovm-value/src/tagged/collection_reads.rs".to_string(),
        mod_stem: "collection_reads".to_string(),
        ident: "CollectionReads".to_string(),
    });

    let mut holders: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut aliases: BTreeSet<(String, String)> = BTreeSet::new();
    let mut renames: BTreeSet<(String, String, String)> = BTreeSet::new();

    loop {
        let mut changed = false;
        let snapshot: Vec<CertType> = cert_types.iter().cloned().collect();

        // 1. Fail-closed on `use ...::CertType as Alias;` renames.
        for r in &all_renames {
            if snapshot.iter().any(|c| {
                c.ident == r.orig_ident
                    && crate_can_see_def_crate(&reach, &r.crate_name, &c.crate_name)
            }) {
                renames.insert((r.file.clone(), r.orig_ident.clone(), r.alias_ident.clone()));
                changed |= cert_types.insert(CertType {
                    crate_name: r.crate_name.clone(),
                    def_file: r.file.clone(),
                    mod_stem: mod_stem_of(&r.file),
                    ident: r.alias_ident.clone(),
                });
            }
        }

        // 2. Fail-closed on `type Alias = ...CertType...;` aliases.
        for a in &all_aliases {
            let matches = a.owned_paths.iter().any(|p| {
                snapshot.iter().any(|c| {
                    path_matches_cert_type(
                        &reach,
                        p,
                        &a.file,
                        &a.crate_name,
                        c,
                        &global_def_counts,
                        &file_imports,
                    )
                })
            });
            if matches {
                aliases.insert((a.file.clone(), a.alias_name.clone()));
                changed |= cert_types.insert(CertType {
                    crate_name: a.crate_name.clone(),
                    def_file: a.file.clone(),
                    mod_stem: mod_stem_of(&a.file),
                    ident: a.alias_name.clone(),
                });
            }
        }

        // 3. Struct & enum fields owning any certificate-bearing type.
        for f in &all_fields {
            let matches = f.owned_paths.iter().any(|p| {
                snapshot.iter().any(|c| {
                    path_matches_cert_type(
                        &reach,
                        p,
                        &f.file,
                        &f.crate_name,
                        c,
                        &global_def_counts,
                        &file_imports,
                    )
                })
            });
            if matches {
                holders.insert((f.file.clone(), f.owner_label.clone(), f.field_name.clone()));
                if !PROPAGATION_STOP_TYPES
                    .iter()
                    .any(|(c, t)| *c == f.crate_name && *t == f.type_name)
                {
                    changed |= cert_types.insert(CertType {
                        crate_name: f.crate_name.clone(),
                        def_file: f.file.clone(),
                        mod_stem: mod_stem_of(&f.file),
                        ident: f.type_name.clone(),
                    });
                }
            }
        }

        if !changed {
            break;
        }
    }

    ClosureResult {
        holders,
        aliases,
        renames,
        cert_types,
        global_def_counts,
        file_imports,
        reach,
    }
}

/// Exact audited transitive inventory of production `(relative_path, owner_type,
/// field_name)` owning a `CollectionReads` certificate directly or transitively.
/// Populated to match the workspace fixed-point closure; every root holder's
/// release site is additionally verified via AST in
/// `root_certificate_holders_clear_every_certificate_field_in_release_methods`.
const ALLOWED_TRANSITIVE_COLLECTION_READS_HOLDERS: &[(&str, &str, &str)] = &[
    // --- Display runtime root container (`RedisplayRuntime::release_observation_certificates`) ---
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "EngineLease::Nested",
        "engine",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "EngineLease::Primary",
        "engine",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "EngineSlot::Idle",
        "0",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "PooledQueryEngine",
        "engine",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "QueryEngineLease",
        "pooled",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "RedisplayRuntime",
        "engine",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "RedisplayRuntime",
        "nested_engines",
    ),
    (
        "crates/neomacs-display-runtime/src/redisplay.rs",
        "RedisplayRuntime",
        "reentrant_query_engines",
    ),
    // --- Layout-pass stack-local / InPass values (rejected as EngineBusy during pass) ---
    (
        "crates/neomacs-layout-engine/src/buffer_source/display_property_render.rs",
        "BufferDisplayPropertyTextReplacementApplyOutcome::String",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/display_property_render.rs",
        "BufferDisplayPropertyTextReplacementRenderOutcome::String",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/producer/mod.rs",
        "BufferElementProducer",
        "source_resolve_state",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BodyCompletionRequest",
        "walk",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BodySourceWalk::Partial",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BodySourceWalk::Unchanged",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BufferSourceRenderAttemptContext",
        "body_completion",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured",
        "freshness_before_chrome",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "BufferSourceRenderAttemptOutcome::Finished",
        "freshness_before_chrome",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/render_attempt.rs",
        "CompletedBodyCertificate",
        "sources",
    ),
    (
        "crates/neomacs-layout-engine/src/buffer_source/walk.rs",
        "BufferSourceWalk",
        "producer",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "Capture",
        "previous",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "CursorSourceDependencies",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::Canonical",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::CanonicalWithFaceDeltas",
        "base",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::CanonicalWithFaceDeltas",
        "face_deltas",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::FrameOnly",
        "fresh",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::FrameOnly",
        "previous",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::PreparedRows",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "DependencyAuthority::PreparedUnion",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "Observation",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
        "Pause",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/lisp_string.rs",
        "LispStringSourceAppendSession",
        "source_state",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/lisp_string.rs",
        "LispStringSourceRowAppendSession",
        "source_session",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/mod.rs",
        "DisplayRowLispStringSourceSession",
        "state",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/replacement.rs",
        "DisplayPropertyReplacementRowRender::String",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/replacement.rs",
        "DisplayPropertyReplacementStringRender",
        "session",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/replacement.rs",
        "DisplayReplacementStringRowSession",
        "source_state",
    ),
    (
        "crates/neomacs-layout-engine/src/display_row/source_state.rs",
        "DisplayRowSourceState",
        "resolve_state",
    ),
    (
        "crates/neomacs-layout-engine/src/display_source_resolver.rs",
        "DisplaySourceResolveState",
        "observed_face_lookups",
    ),
    (
        "crates/neomacs-layout-engine/src/display_source_resolver.rs",
        "DisplaySourceResolveState",
        "observed_multi_face_lookups",
    ),
    (
        "crates/neomacs-layout-engine/src/display_source_resolver.rs",
        "ObservedFaceLookup",
        "reads",
    ),
    // Per-attempt presentation state of a live frame pass (stack-local; a
    // release during the pass is refused as EngineBusy).
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "FramePresentationState::Live",
        "previous_visual_history",
    ),
    // --- LayoutEngine & WindowLayoutQueryEngine retained caches (AST-verified in release_observation_certificates) ---
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "frame_visual_histories",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "prepared_viewports",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "query_cache",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "retained_by_frame",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "scroll_coverage",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "LayoutEngine",
        "scroll_preview_coverage",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "RedisplayLispLedger",
        "cursor_sources",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "RedisplayLispLedger",
        "replay_sources",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "RetainedFrameState",
        "scroll_preview_coverage",
    ),
    (
        "crates/neomacs-layout-engine/src/engine.rs",
        "WindowLayoutQueryEngine",
        "inner",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/auxiliary_coverage.rs",
        "AuxiliaryPreparation::Ready",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/auxiliary_coverage.rs",
        "PreparedAuxiliaryScrollCoverage",
        "staged_exports",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/auxiliary_coverage.rs",
        "StagedAuxiliaryExport",
        "last_export",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports.rs",
        "ExportedCoverage",
        "last_export",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports.rs",
        "PreparedViewport",
        "payload",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports.rs",
        "PreparedViewportPayload",
        "cursor_sources",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports.rs",
        "PreparedViewports",
        "entries",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports.rs",
        "PreparedViewports",
        "exports",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports/export.rs",
        "CoverageExportInputs",
        "pages",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/prepared_viewports/export.rs",
        "StagedAuxiliaryLastExport::Set",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/query_cache.rs",
        "Entry",
        "payload",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/query_cache.rs",
        "Payload::Certified",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/query_cache.rs",
        "Payload::Legacy",
        "collections",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/query_cache.rs",
        "QueryCache",
        "entries",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/rows_lifetime.rs",
        "AdmissionCompletion",
        "candidate",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/rows_lifetime/owned.rs",
        "OriginalRowsCapture",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/rows_lifetime/owned.rs",
        "PublicationCandidate",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/rows_lifetime/owned.rs",
        "StoredRows",
        "0",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_coverage.rs",
        "Admission",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_coverage.rs",
        "Capture",
        "reads",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_coverage.rs",
        "ScrollCoverage",
        "admission",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_coverage.rs",
        "ScrollCoverage",
        "capture",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_coverage.rs",
        "ScrollCoverage",
        "deferred",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_preview.rs",
        "CertifiedPreviewCoverage",
        "coverage",
    ),
    (
        "crates/neomacs-layout-engine/src/engine/scroll_preview.rs",
        "ScrollPreviewCoverage",
        "entries",
    ),
    (
        "crates/neomacs-layout-engine/src/frame_visual_history.rs",
        "FrameVisualHistories",
        "by_frame",
    ),
    (
        "crates/neomacs-layout-engine/src/frame_visual_history.rs",
        "FrameVisualHistory",
        "cursor_sources",
    ),
    // --- Buffer word-wrap caches (cleared at kill time in mark_killed_after_local_reset + BufferManager::clear_all_word_wrap_policy_caches) ---
    (
        "crates/neovm-edit/src/buffer/buffer.rs",
        "Buffer",
        "word_wrap_policy_cache",
    ),
    (
        "crates/neovm-edit/src/buffer/buffer.rs",
        "BufferManager",
        "current_ptr",
    ),
    (
        "crates/neovm-edit/src/buffer/buffer.rs",
        "BufferStorage",
        "buffers",
    ),
    (
        "crates/neovm-edit/src/buffer/buffer.rs",
        "BufferStorage",
        "dead_buffers",
    ),
    (
        "crates/neovm-edit/src/buffer/buffer.rs",
        "LiveBuffers",
        "slots",
    ),
    (
        "crates/neovm-edit/src/emacs_core/editing/word_wrap.rs",
        "CachedWordWrapPolicy",
        "dependencies",
    ),
];

const ALLOWED_CERT_TYPE_ALIASES: &[(&str, &str)] = &[];
const ALLOWED_CERT_USE_RENAMES: &[(&str, &str, &str)] = &[];

#[test]
fn production_collection_reads_holders_match_audited_era_release_inventory() {
    let closure = compute_transitive_collection_reads_closure();

    let expected_aliases: BTreeSet<(String, String)> = ALLOWED_CERT_TYPE_ALIASES
        .iter()
        .map(|(f, a)| (f.to_string(), a.to_string()))
        .collect();
    if closure.aliases != expected_aliases {
        panic!(
            "Unallowlisted type alias(es) of certificate-bearing types (fail-closed N2)!\n\
             Actual: {:#?}\nExpected: {:#?}",
            closure.aliases, expected_aliases
        );
    }

    let expected_renames: BTreeSet<(String, String, String)> = ALLOWED_CERT_USE_RENAMES
        .iter()
        .map(|(f, o, a)| (f.to_string(), o.to_string(), a.to_string()))
        .collect();
    if closure.renames != expected_renames {
        panic!(
            "Unallowlisted `use ... as ...` rename(s) of certificate-bearing types (fail-closed N2)!\n\
             Actual: {:#?}\nExpected: {:#?}",
            closure.renames, expected_renames
        );
    }

    let expected: BTreeSet<(String, String, String)> = ALLOWED_TRANSITIVE_COLLECTION_READS_HOLDERS
        .iter()
        .map(|(file, ty, field)| (file.to_string(), ty.to_string(), field.to_string()))
        .collect();

    if closure.holders != expected {
        let added: Vec<_> = closure.holders.difference(&expected).collect();
        let removed: Vec<_> = expected.difference(&closure.holders).collect();
        panic!(
            "Transitive CollectionReads certificate holder inventory drifted!\n\
             Added (must be wired into release_observation_certificates_for_era_transition / teardown / kill_buffer before allowlisting): {added:#?}\n\
             Removed (stale allowlist entries): {removed:#?}"
        );
    }
}

fn find_impl_method_block(file: &Path, impl_type: &str, method_name: &str) -> syn::Block {
    let text = std::fs::read_to_string(file)
        .unwrap_or_else(|err| panic!("read {}: {err}", file.display()));
    let parsed =
        syn::parse_file(&text).unwrap_or_else(|err| panic!("parse {}: {err}", file.display()));
    for item in parsed.items {
        let syn::Item::Impl(item_impl) = item else {
            continue;
        };
        let syn::Type::Path(tp) = &*item_impl.self_ty else {
            continue;
        };
        if !tp
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == impl_type)
        {
            continue;
        }
        for impl_item in item_impl.items {
            let syn::ImplItem::Fn(func) = impl_item else {
                continue;
            };
            if func.sig.ident == method_name {
                return func.block;
            }
        }
    }
    panic!(
        "could not find `impl {impl_type} {{ fn {method_name} }}` in {}",
        file.display()
    );
}

fn self_field_name(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Field(field) => {
            if let syn::Expr::Path(p) = &*field.base
                && p.path.is_ident("self")
                && let syn::Member::Named(ident) = &field.member
            {
                Some(ident.to_string())
            } else {
                None
            }
        }
        syn::Expr::Paren(p) => self_field_name(&p.expr),
        syn::Expr::Group(g) => self_field_name(&g.expr),
        _ => None,
    }
}

fn is_none_expr(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "None"),
        syn::Expr::Paren(p) => is_none_expr(&p.expr),
        syn::Expr::Group(g) => is_none_expr(&g.expr),
        _ => false,
    }
}

/// Whether `rhs` in `self.<field> = <rhs>` is a clearing/reset value:
/// - `None`
/// - `Default::default()` / `Type::default()` / `Vec::new()`
/// - a unit enum variant path (e.g. `QueryRowCoverage::Complete`,
///   `QueryBodyCacheState::Disabled`) containing at least two path segments.
fn is_clearing_assign_rhs(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Paren(p) => is_clearing_assign_rhs(&p.expr),
        syn::Expr::Group(g) => is_clearing_assign_rhs(&g.expr),
        syn::Expr::Path(p) => {
            let segs = &p.path.segments;
            is_none_expr(expr) || segs.len() >= 2
        }
        syn::Expr::Call(call) => {
            if !call.args.is_empty() {
                return false;
            }
            if let syn::Expr::Path(p) = &*call.func {
                p.path
                    .segments
                    .last()
                    .is_some_and(|seg| seg.ident == "default" || seg.ident == "new")
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Extract `self.<field>` names that are semantically CLEARED in `block` (L1):
/// - `self.<field> = <clearing rhs>` (`None`, `::default()`, `::new()`, unit variant)
/// - `self.<field>.clear()` / `self.<field>.take()` /
///   `self.<field>.release_observation_certificates()`
///
/// Mere reads (such as `let _ = self.field.len();`) are NOT accepted.
fn cleared_self_fields_in_block(block: &syn::Block) -> BTreeSet<String> {
    struct ClearCollector {
        fields: BTreeSet<String>,
    }
    impl<'ast> Visit<'ast> for ClearCollector {
        fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
            if let Some(name) = self_field_name(&node.left)
                && is_clearing_assign_rhs(&node.right)
            {
                self.fields.insert(name);
            }
            syn::visit::visit_expr_assign(self, node);
        }

        fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
            let method = node.method.to_string();
            if matches!(
                method.as_str(),
                "clear" | "take" | "release_observation_certificates"
            ) && node.args.is_empty()
                && let Some(name) = self_field_name(&node.receiver)
            {
                self.fields.insert(name);
            }
            syn::visit::visit_expr_method_call(self, node);
        }
    }

    let mut collector = ClearCollector {
        fields: BTreeSet::new(),
    };
    collector.visit_block(block);
    collector.fields
}

/// Extract `self.<field>` names whose `RefCell` is mutably borrowed via
/// `let mut <local> = self.<field>.try_borrow_mut()...;` (or `.borrow_mut()`)
/// AND where `<local>` (or a pattern binding unwrapped from `<local>`, such as
/// `let EngineSlot::Idle(engine) = &mut *slot` or
/// `if let Some(q) = reentrant.as_mut()`) invokes `.<release_method>()` (L1).
fn mutably_delegated_self_fields_in_block(
    block: &syn::Block,
    release_method: &str,
) -> BTreeSet<String> {
    fn collect_pat_idents(pat: &syn::Pat, out: &mut Vec<String>) {
        match pat {
            syn::Pat::Ident(pi) => out.push(pi.ident.to_string()),
            syn::Pat::TupleStruct(ts) => {
                for elem in &ts.elems {
                    collect_pat_idents(elem, out);
                }
            }
            syn::Pat::Struct(st) => {
                for f in &st.fields {
                    collect_pat_idents(&f.pat, out);
                }
            }
            syn::Pat::Tuple(t) => {
                for elem in &t.elems {
                    collect_pat_idents(elem, out);
                }
            }
            syn::Pat::Reference(r) => collect_pat_idents(&r.pat, out),
            syn::Pat::Type(t) => collect_pat_idents(&t.pat, out),
            syn::Pat::Paren(p) => collect_pat_idents(&p.pat, out),
            _ => {}
        }
    }

    fn root_ident_of_expr(expr: &syn::Expr) -> Option<String> {
        match expr {
            syn::Expr::Path(p) => p.path.get_ident().map(|i| i.to_string()),
            syn::Expr::Reference(r) => root_ident_of_expr(&r.expr),
            syn::Expr::Unary(u) => root_ident_of_expr(&u.expr),
            syn::Expr::Try(t) => root_ident_of_expr(&t.expr),
            syn::Expr::Paren(p) => root_ident_of_expr(&p.expr),
            syn::Expr::Group(g) => root_ident_of_expr(&g.expr),
            syn::Expr::MethodCall(mc) => root_ident_of_expr(&mc.receiver),
            // `pooled.engine` delegates through the binding it projects from.
            syn::Expr::Field(f) => root_ident_of_expr(&f.base),
            _ => None,
        }
    }

    fn borrowed_self_field(expr: &syn::Expr) -> Option<String> {
        match expr {
            syn::Expr::Try(t) => borrowed_self_field(&t.expr),
            syn::Expr::Paren(p) => borrowed_self_field(&p.expr),
            syn::Expr::Group(g) => borrowed_self_field(&g.expr),
            syn::Expr::MethodCall(mc) => {
                let m = mc.method.to_string();
                if matches!(m.as_str(), "try_borrow_mut" | "borrow_mut") {
                    self_field_name(&mc.receiver)
                } else {
                    borrowed_self_field(&mc.receiver)
                }
            }
            _ => None,
        }
    }

    struct DelegateCollector<'a> {
        release_method: &'a str,
        /// Maps each local variable name back to the `self.<field>` it borrows from.
        var_to_field: BTreeMap<String, String>,
        released_fields: BTreeSet<String>,
    }

    impl<'ast> Visit<'ast> for DelegateCollector<'_> {
        fn visit_local(&mut self, node: &'ast syn::Local) {
            if let Some(init) = &node.init {
                let field_opt = borrowed_self_field(&init.expr).or_else(|| {
                    root_ident_of_expr(&init.expr).and_then(|v| self.var_to_field.get(&v).cloned())
                });
                if let Some(field) = field_opt {
                    let mut idents = Vec::new();
                    collect_pat_idents(&node.pat, &mut idents);
                    for id in idents {
                        self.var_to_field.insert(id, field.clone());
                    }
                }
            }
            syn::visit::visit_local(self, node);
        }

        fn visit_expr_let(&mut self, node: &'ast syn::ExprLet) {
            if let Some(v) = root_ident_of_expr(&node.expr)
                && let Some(field) = self.var_to_field.get(&v).cloned()
            {
                let mut idents = Vec::new();
                collect_pat_idents(&node.pat, &mut idents);
                for id in idents {
                    self.var_to_field.insert(id, field.clone());
                }
            }
            syn::visit::visit_expr_let(self, node);
        }

        /// `for item in guard.iter_mut() { item.release() }` delegates to the
        /// field `guard` borrows, exactly like a `let` binding of one element.
        fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
            if let Some(v) = root_ident_of_expr(&node.expr)
                && let Some(field) = self.var_to_field.get(&v).cloned()
            {
                let mut idents = Vec::new();
                collect_pat_idents(&node.pat, &mut idents);
                for id in idents {
                    self.var_to_field.insert(id, field.clone());
                }
            }
            syn::visit::visit_expr_for_loop(self, node);
        }

        fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
            if node.method == self.release_method
                && node.args.is_empty()
                && let Some(v) = root_ident_of_expr(&node.receiver)
                && let Some(field) = self.var_to_field.get(&v)
            {
                self.released_fields.insert(field.clone());
            }
            syn::visit::visit_expr_method_call(self, node);
        }
    }

    let mut collector = DelegateCollector {
        release_method,
        var_to_field: BTreeMap::new(),
        released_fields: BTreeSet::new(),
    };
    collector.visit_block(block);
    collector.released_fields
}

/// Whether `block` contains a call `self.<method_name>(None)` (L1: rejects
/// `Some(x)` or arbitrary arguments).
fn has_self_call_with_none_arg(block: &syn::Block, method_name: &str) -> bool {
    struct NoneCallFinder<'a> {
        method_name: &'a str,
        found: bool,
    }
    impl<'ast> Visit<'ast> for NoneCallFinder<'_> {
        fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
            if node.method == self.method_name
                && node.args.len() == 1
                && let syn::Expr::Path(p) = &*node.receiver
                && p.path.is_ident("self")
                && is_none_expr(&node.args[0])
            {
                self.found = true;
            }
            syn::visit::visit_expr_method_call(self, node);
        }
    }
    let mut finder = NoneCallFinder {
        method_name,
        found: false,
    };
    finder.visit_block(block);
    finder.found
}

/// Extract `self.<field>` names iterated via `for <var> in self.<field>.values()`
/// (or `.values_mut()` / `.iter()`) where the loop body calls
/// `<var>.<clear_method>(None)` (L1: rejects mere `self.dead_buffers.len()` or
/// `Some(x)`).
fn iterated_none_cleared_self_fields_in_block(
    block: &syn::Block,
    clear_method: &str,
) -> BTreeSet<String> {
    struct LoopClearFinder<'a> {
        clear_method: &'a str,
        cleared_fields: BTreeSet<String>,
    }
    impl<'ast> Visit<'ast> for LoopClearFinder<'_> {
        fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
            if let syn::Pat::Ident(loop_var) = &*node.pat
                && let syn::Expr::MethodCall(iter_call) = &*node.expr
                && matches!(
                    iter_call.method.to_string().as_str(),
                    "values" | "values_mut" | "iter" | "iter_mut"
                )
                && let Some(field) = self_field_name(&iter_call.receiver)
            {
                struct BodyCheck<'b> {
                    var: String,
                    clear_method: &'b str,
                    ok: bool,
                }
                impl<'ast> Visit<'ast> for BodyCheck<'_> {
                    fn visit_expr_method_call(&mut self, mc: &'ast syn::ExprMethodCall) {
                        if mc.method == self.clear_method
                            && mc.args.len() == 1
                            && let syn::Expr::Path(p) = &*mc.receiver
                            && p.path.is_ident(&self.var)
                            && is_none_expr(&mc.args[0])
                        {
                            self.ok = true;
                        }
                        syn::visit::visit_expr_method_call(self, mc);
                    }
                }
                let mut body_check = BodyCheck {
                    var: loop_var.ident.to_string(),
                    clear_method: self.clear_method,
                    ok: false,
                };
                body_check.visit_block(&node.body);
                if body_check.ok {
                    self.cleared_fields.insert(field);
                }
            }
            syn::visit::visit_expr_for_loop(self, node);
        }
    }
    let mut finder = LoopClearFinder {
        clear_method,
        cleared_fields: BTreeSet::new(),
    };
    finder.visit_block(block);
    finder.cleared_fields
}

#[test]
fn root_certificate_holders_clear_every_certificate_field_in_release_methods() {
    let root = workspace_root();
    let closure = compute_transitive_collection_reads_closure();

    // 1. Every certificate-bearing field on `LayoutEngine` MUST be semantically
    //    cleared in `LayoutEngine::release_observation_certificates(&mut self)`.
    let engine_rs = root.join("crates/neomacs-layout-engine/src/engine.rs");
    let layout_engine_cert_fields: BTreeSet<String> = closure
        .holders
        .iter()
        .filter(|(f, ty, _)| {
            f == "crates/neomacs-layout-engine/src/engine.rs" && ty == "LayoutEngine"
        })
        .map(|(_, _, field)| field.clone())
        .collect();
    assert!(
        !layout_engine_cert_fields.is_empty(),
        "expected non-empty LayoutEngine certificate-bearing field set"
    );
    let layout_block = find_impl_method_block(
        &engine_rs,
        "LayoutEngine",
        "release_observation_certificates",
    );
    let released_layout_fields = cleared_self_fields_in_block(&layout_block);
    let missing_layout_fields: Vec<_> = layout_engine_cert_fields
        .difference(&released_layout_fields)
        .collect();
    assert!(
        missing_layout_fields.is_empty(),
        "LayoutEngine::release_observation_certificates omits or fails to clear certificate-bearing fields: {missing_layout_fields:?}"
    );

    // 2. Every certificate-bearing field on `WindowLayoutQueryEngine` (derived
    //    from the closure, L1) MUST be cleared/released in
    //    `WindowLayoutQueryEngine::release_observation_certificates`.
    let query_engine_cert_fields: BTreeSet<String> = closure
        .holders
        .iter()
        .filter(|(f, ty, _)| {
            f == "crates/neomacs-layout-engine/src/engine.rs" && ty == "WindowLayoutQueryEngine"
        })
        .map(|(_, _, field)| field.clone())
        .collect();
    assert!(
        !query_engine_cert_fields.is_empty(),
        "expected non-empty WindowLayoutQueryEngine certificate-bearing field set"
    );
    let query_engine_block = find_impl_method_block(
        &engine_rs,
        "WindowLayoutQueryEngine",
        "release_observation_certificates",
    );
    let released_query_fields = cleared_self_fields_in_block(&query_engine_block);
    let missing_query_fields: Vec<_> = query_engine_cert_fields
        .difference(&released_query_fields)
        .collect();
    assert!(
        missing_query_fields.is_empty(),
        "WindowLayoutQueryEngine::release_observation_certificates omits or fails to release certificate-bearing fields: {missing_query_fields:?}"
    );

    // 3. Every certificate-bearing field on `RedisplayRuntime` (derived from
    //    the closure) MUST be mutably borrowed and delegated to
    //    `.release_observation_certificates()` in
    //    `RedisplayRuntime::release_observation_certificates`.
    let redisplay_rs = root.join("crates/neomacs-display-runtime/src/redisplay.rs");
    let redisplay_cert_fields: BTreeSet<String> = closure
        .holders
        .iter()
        .filter(|(f, ty, _)| {
            f == "crates/neomacs-display-runtime/src/redisplay.rs" && ty == "RedisplayRuntime"
        })
        .map(|(_, _, field)| field.clone())
        .collect();
    assert!(
        !redisplay_cert_fields.is_empty(),
        "expected non-empty RedisplayRuntime certificate-bearing field set"
    );
    let redisplay_block = find_impl_method_block(
        &redisplay_rs,
        "RedisplayRuntime",
        "release_observation_certificates",
    );
    let mut released_redisplay_fields = cleared_self_fields_in_block(&redisplay_block);
    released_redisplay_fields.extend(mutably_delegated_self_fields_in_block(
        &redisplay_block,
        "release_observation_certificates",
    ));
    let missing_redisplay: Vec<_> = redisplay_cert_fields
        .difference(&released_redisplay_fields)
        .collect();
    assert!(
        missing_redisplay.is_empty(),
        "RedisplayRuntime::release_observation_certificates omits or fails to delegate certificate-bearing fields: {missing_redisplay:?}"
    );

    // 4. `Buffer`'s certificate-bearing fields (derived from the closure, L1)
    //    must be cleared at kill time (`Buffer::mark_killed_after_local_reset`
    //    calling `self.store_word_wrap_policy_cache(None)` with literal `None`),
    //    and `BufferManager::clear_all_word_wrap_policy_caches` must iterate
    //    EVERY certificate-bearing field on `BufferStorage` (`buffers`,
    //    `dead_buffers`) and call `.store_word_wrap_policy_cache(None)`.
    let buffer_rs = root.join("crates/neovm-edit/src/buffer/buffer.rs");
    let buffer_cert_fields: BTreeSet<String> = closure
        .holders
        .iter()
        .filter(|(f, ty, _)| f == "crates/neovm-edit/src/buffer/buffer.rs" && ty == "Buffer")
        .map(|(_, _, field)| field.clone())
        .collect();
    assert_eq!(
        buffer_cert_fields,
        BTreeSet::from(["word_wrap_policy_cache".to_string()]),
        "Buffer gained or lost certificate-bearing fields; update kill-time release audit: {buffer_cert_fields:?}"
    );
    let kill_block = find_impl_method_block(&buffer_rs, "Buffer", "mark_killed_after_local_reset");
    assert!(
        has_self_call_with_none_arg(&kill_block, "store_word_wrap_policy_cache"),
        "Buffer::mark_killed_after_local_reset must call `self.store_word_wrap_policy_cache(None)` at kill time (N1/L1)"
    );

    let buffer_storage_cert_fields: BTreeSet<String> = closure
        .holders
        .iter()
        .filter(|(f, ty, _)| f == "crates/neovm-edit/src/buffer/buffer.rs" && ty == "BufferStorage")
        .map(|(_, _, field)| field.clone())
        .collect();
    assert!(
        !buffer_storage_cert_fields.is_empty(),
        "expected non-empty BufferStorage certificate-bearing field set"
    );
    let mgr_clear_block = find_impl_method_block(
        &buffer_rs,
        "BufferManager",
        "clear_all_word_wrap_policy_caches",
    );
    let mgr_cleared_fields = iterated_none_cleared_self_fields_in_block(
        &mgr_clear_block,
        "store_word_wrap_policy_cache",
    );
    let missing_buffer_storage_fields: Vec<_> = buffer_storage_cert_fields
        .difference(&mgr_cleared_fields)
        .collect();
    assert!(
        missing_buffer_storage_fields.is_empty(),
        "BufferManager::clear_all_word_wrap_policy_caches fails to clear BufferStorage certificate-bearing fields with None: {missing_buffer_storage_fields:?}"
    );
}

/// Negative controls for L1: prove that mere field reads, non-None stores, and
/// non-clearing borrows are rejected by the AST release checkers.
#[test]
fn release_site_ast_checkers_reject_reads_and_non_none_stores() {
    let read_only: syn::Block = syn::parse_quote!({
        let _ = self.prepared_viewports.len();
        self.retained_frame = Some(x);
    });
    assert!(
        cleared_self_fields_in_block(&read_only).is_empty(),
        "mere `.len()` read or `Some(...)` assignment must NOT count as clearing"
    );

    let real_clear: syn::Block = syn::parse_quote!({
        self.prepared_viewports = PreparedViewports::default();
        self.window_snapshots.clear();
        self.retained_frame = None;
        self.inner.release_observation_certificates();
    });
    assert_eq!(
        cleared_self_fields_in_block(&real_clear),
        BTreeSet::from([
            "prepared_viewports".to_string(),
            "window_snapshots".to_string(),
            "retained_frame".to_string(),
            "inner".to_string(),
        ])
    );

    let bad_store: syn::Block = syn::parse_quote!({
        self.store_word_wrap_policy_cache(Some(policy));
    });
    assert!(
        !has_self_call_with_none_arg(&bad_store, "store_word_wrap_policy_cache"),
        "`store_word_wrap_policy_cache(Some(...))` must be rejected"
    );

    let bad_loop: syn::Block = syn::parse_quote!({
        let _ = self.dead_buffers.len();
        for buffer in self.buffers.values() {
            buffer.store_word_wrap_policy_cache(Some(p));
        }
    });
    assert!(
        iterated_none_cleared_self_fields_in_block(&bad_loop, "store_word_wrap_policy_cache")
            .is_empty(),
        "mere `dead_buffers.len()` or `Some(p)` loop must be rejected"
    );

    let bad_delegate: syn::Block = syn::parse_quote!({
        let slot = self.engine.try_borrow()?;
        let _ = slot;
    });
    assert!(
        mutably_delegated_self_fields_in_block(&bad_delegate, "release_observation_certificates")
            .is_empty(),
        "non-mut borrow without delegating release must be rejected"
    );
}

/// Production sites explicitly allowed to call the fail-closed `Pinned`
/// `collection_reads::capture` / `collection_reads::capture_normalized` entry
/// points (currently empty: every production capture must classify its holder
/// explicitly via `capture_for_memo` / `capture_normalized_for_memo`, or be
/// audited and added here if a genuinely non-releasable `Pinned` production
/// holder is ever justified).
const ALLOWED_PINNED_PRODUCTION_CAPTURE_SITES: &[(&str, &str)] = &[];

struct PinnedCaptureVisitor {
    file: String,
    imported_pinned_idents: BTreeSet<String>,
    violations: BTreeSet<(String, String)>,
}

impl PinnedCaptureVisitor {
    fn collect_use_tree(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.collect_use_tree(prefix, &path.tree);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let ident = name.ident.to_string();
                if prefix.last().is_some_and(|seg| seg == "collection_reads")
                    && matches!(ident.as_str(), "capture" | "capture_normalized")
                {
                    self.imported_pinned_idents.insert(ident.clone());
                    self.violations
                        .insert((self.file.clone(), format!("use collection_reads::{ident}")));
                }
            }
            syn::UseTree::Rename(rename) => {
                let ident = rename.ident.to_string();
                let alias = rename.rename.to_string();
                if prefix.last().is_some_and(|seg| seg == "collection_reads")
                    && matches!(ident.as_str(), "capture" | "capture_normalized")
                {
                    self.imported_pinned_idents.insert(alias.clone());
                    self.violations.insert((
                        self.file.clone(),
                        format!("use collection_reads::{ident} as {alias}"),
                    ));
                }
            }
            syn::UseTree::Glob(_) => {
                if prefix.last().is_some_and(|seg| seg == "collection_reads") {
                    self.violations
                        .insert((self.file.clone(), "use collection_reads::*".to_string()));
                }
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.collect_use_tree(prefix, item);
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for PinnedCaptureVisitor {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_impl_item_fn(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_item_impl(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        let mut prefix = Vec::new();
        self.collect_use_tree(&mut prefix, &item.tree);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(expr_path) = call.func.as_ref() {
            let segs: Vec<String> = expr_path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let last = segs.last().map(String::as_str);
            let prev = segs
                .len()
                .checked_sub(2)
                .and_then(|idx| segs.get(idx))
                .map(String::as_str);
            if prev == Some("collection_reads")
                && matches!(last, Some("capture" | "capture_normalized"))
            {
                self.violations
                    .insert((self.file.clone(), format!("{}()", segs.join("::"))));
            } else if segs.len() == 1
                && let Some(ident) = last
                && self.imported_pinned_idents.contains(ident)
            {
                self.violations
                    .insert((self.file.clone(), format!("{ident}()")));
            }
        }
        syn::visit::visit_expr_call(self, call);
    }
}

/// LOW-2 classification guard: forbid production calls or imports of the
/// fail-closed `Pinned` `collection_reads::capture` /
/// `collection_reads::capture_normalized` entry points outside an explicit
/// allowlist, so a new released memo cache cannot silently classify itself as
/// `Pinned` and block parallel era admission in GUI sessions.
#[test]
fn architecture_production_collection_reads_captures_classify_holder_explicitly() {
    let mut violations: BTreeSet<(String, String)> = BTreeSet::new();
    for (relative, _crate_name, path) in workspace_production_source_files() {
        if relative == "crates/neovm-value/src/tagged/collection_reads.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        let parsed = syn::parse_file(&text).unwrap_or_else(|err| panic!("parse {relative}: {err}"));
        let mut visitor = PinnedCaptureVisitor {
            file: relative,
            imported_pinned_idents: BTreeSet::new(),
            violations: BTreeSet::new(),
        };
        visitor.visit_file(&parsed);
        violations.extend(visitor.violations);
    }
    let expected: BTreeSet<(String, String)> = ALLOWED_PINNED_PRODUCTION_CAPTURE_SITES
        .iter()
        .map(|(f, site)| (f.to_string(), site.to_string()))
        .collect();
    if violations != expected {
        let added: Vec<_> = violations.difference(&expected).collect();
        let removed: Vec<_> = expected.difference(&violations).collect();
        panic!(
            "Production `collection_reads::capture` / `capture_normalized` sites diverged from allowlist!\n\
             Added (use `capture_for_memo` / `capture_normalized_for_memo` for released caches, or audit and allowlist genuinely Pinned holders): {added:#?}\n\
             Removed (stale allowlist entries): {removed:#?}"
        );
    }
}

/// Exact audited inventory of production `thread_local!` statics whose type
/// transitively owns a `CollectionReads` certificate.
///
/// `cursor_source_dependencies::ACTIVE` is scoped to a `Capture` RAII guard
/// (cleared on drop and across `Pause` around Lisp callbacks); if a bug ever
/// leaks it across a redisplay pass, `live_admission` refuses era open with a
/// permanent `ObservationCertificateReleaseSurvivor` diagnostic.
const ALLOWED_TLS_COLLECTION_READS_STATICS: &[(&str, &str)] = &[(
    "crates/neomacs-layout-engine/src/cursor_source_dependencies.rs",
    "ACTIVE",
)];

struct TlsStaticVisitor<'a> {
    file: String,
    crate_name: String,
    closure: &'a ClosureResult,
    found: BTreeSet<(String, String)>,
}

impl<'ast> Visit<'ast> for TlsStaticVisitor<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        syn::visit::visit_item_fn(self, item);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        if item
            .mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "thread_local")
        {
            let parser = |input: syn::parse::ParseStream<'_>| -> syn::Result<Vec<syn::ItemStatic>> {
                let mut statics = Vec::new();
                while !input.is_empty() {
                    statics.push(input.parse::<syn::ItemStatic>()?);
                }
                Ok(statics)
            };
            if let Ok(statics) = syn::parse::Parser::parse2(parser, item.mac.tokens.clone()) {
                for st in statics {
                    if is_cfg_test(&st.attrs) {
                        continue;
                    }
                    let mut paths = Vec::new();
                    collect_owned_type_paths(&st.ty, &mut paths);
                    let holds_cert = paths.iter().any(|path| {
                        self.closure.cert_types.iter().any(|cert| {
                            path_matches_cert_type(
                                &self.closure.reach,
                                path,
                                &self.file,
                                &self.crate_name,
                                cert,
                                &self.closure.global_def_counts,
                                &self.closure.file_imports,
                            )
                        })
                    });
                    if holds_cert {
                        self.found.insert((self.file.clone(), st.ident.to_string()));
                    }
                }
            }
        }
    }
}

/// LOW-2 TLS complement to `production_collection_reads_holders_match_audited_era_release_inventory`:
/// struct/enum field scanning alone does not inspect `thread_local!` statics
/// such as `cursor_source_dependencies::ACTIVE`. Audit every production
/// `thread_local!` static whose type transitively contains `CollectionReads`.
#[test]
fn architecture_production_thread_local_collection_reads_holders_are_audited() {
    let closure = compute_transitive_collection_reads_closure();
    let mut found: BTreeSet<(String, String)> = BTreeSet::new();
    for (relative, crate_name, path) in workspace_production_source_files() {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        let parsed = syn::parse_file(&text).unwrap_or_else(|err| panic!("parse {relative}: {err}"));
        let mut visitor = TlsStaticVisitor {
            file: relative,
            crate_name,
            closure: &closure,
            found: BTreeSet::new(),
        };
        visitor.visit_file(&parsed);
        found.extend(visitor.found);
    }
    let expected: BTreeSet<(String, String)> = ALLOWED_TLS_COLLECTION_READS_STATICS
        .iter()
        .map(|(f, name)| (f.to_string(), name.to_string()))
        .collect();
    if found != expected {
        let added: Vec<_> = found.difference(&expected).collect();
        let removed: Vec<_> = expected.difference(&found).collect();
        panic!(
            "Production `thread_local!` statics holding `CollectionReads` diverged from audited inventory!\n\
             Added: {added:#?}\n\
             Removed: {removed:#?}"
        );
    }
}
