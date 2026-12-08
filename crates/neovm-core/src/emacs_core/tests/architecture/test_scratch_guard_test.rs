//! Test scratch ownership fence. This is a source check, not a filesystem sandbox.
//!
//! Parse actual Rust expressions (never embedded source strings), follow local
//! path bindings and source-derived creator-helper parameters, and reject writes
//! into a raw temporary leaf. Scoped tempfile owners and the shared scratch
//! owners are allowed, including standard TempDir/Builder owners and custom
//! directory owners with a directly source-proved Drop cleanup. Path copies
//! must retain provenance; path operands must be owned or provably relative.
//! Unowned operands become findings only when temporary/scratch provenance
//! reaches a filesystem creation; generic user/build output remains valid.
//! There is no inventory of grandfathered creation sites.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

const OWNER_MODULE: &str = "crates/neomacs-test-env/src/scratch.rs";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Place {
    #[default]
    Unknown,
    Checkout,
    Temporary {
        leaf: bool,
    },
    Owned,
    Unowned,
    TempBuilder,
    // Immutable checked child bytes; this carries no directory lease.
    Relative,
    // Only the real validator's Result may use its inherent success adapters.
    RelativeResult,
}

// Placement beneath a live owner is different from carrying that owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ValueKind {
    #[default]
    Unknown,
    DirectoryOwner,
    CopiedPath,
}

// A relative path needs this many ancestors before adding its child suffix.
// Keeping both counts preserves an upward excursion even after a later join.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PathSteps {
    parents: usize,
    children: usize,
}

impl PathSteps {
    fn then(self, next: Self) -> Self {
        Self {
            parents: self.parents + next.parents.saturating_sub(self.children),
            children: next.children + self.children.saturating_sub(next.parents),
        }
    }

    fn alternatives(self, other: Self) -> Self {
        let parents = self.parents.max(other.parents);
        Self {
            parents,
            children: (parents - self.parents + self.children)
                .min(parents - other.parents + other.children),
        }
    }

    fn requirements(self, other: Self) -> Self {
        let parents = self.parents.max(other.parents);
        Self {
            parents,
            // Any child creation makes a raw temporary base a leaf. Unlike
            // return alternatives, sinks must retain that deepest creation.
            children: (parents - self.parents + self.children)
                .max(parents - other.parents + other.children),
        }
    }
}

// None means the parameter's relative ancestry cannot be proved.
type ParameterPaths = BTreeMap<usize, Option<PathSteps>>;

fn merge_parameter_paths(target: &mut ParameterPaths, source: &ParameterPaths) {
    for (&index, &steps) in source {
        target
            .entry(index)
            .and_modify(|previous| {
                *previous = match (*previous, steps) {
                    (Some(left), Some(right)) => Some(left.alternatives(right)),
                    _ => None,
                };
            })
            .or_insert(steps);
    }
}

fn merge_creation_paths(target: &mut ParameterPaths, source: &ParameterPaths) {
    for (&index, &steps) in source {
        target
            .entry(index)
            .and_modify(|previous| {
                *previous = match (*previous, steps) {
                    (Some(left), Some(right)) => Some(left.requirements(right)),
                    _ => None,
                };
            })
            .or_insert(steps);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Origin {
    place: Place,
    parameters: ParameterPaths,
    value_kind: ValueKind,
    // Minimum lexical depth beneath the owner root across alternatives.
    owned_depth: usize,
    // Exact literal text, including local bindings and simple formatting.
    literal: Option<String>,
    // Generic user/build paths stay outside the scratch policy.
    scratch: bool,
}

impl Origin {
    fn at(place: Place) -> Self {
        let scratch = matches!(place, Place::Owned | Place::Temporary { .. });
        let value_kind = if place == Place::Owned {
            ValueKind::DirectoryOwner
        } else {
            ValueKind::Unknown
        };
        Self {
            place,
            parameters: ParameterPaths::new(),
            value_kind,
            owned_depth: 0,
            literal: None,
            scratch,
        }
    }
    fn raw_leaf(&self) -> bool {
        self.place == Place::Temporary { leaf: true }
            || (self.place == Place::Unowned && self.scratch)
    }
}

fn alternatives(left: Origin, right: Origin) -> Origin {
    let place = match (&left.place, &right.place) {
        (Place::Unowned, _) | (_, Place::Unowned) => Place::Unowned,
        (Place::Temporary { leaf: a }, Place::Temporary { leaf: b }) => {
            Place::Temporary { leaf: *a || *b }
        }
        (Place::Temporary { leaf }, _) | (_, Place::Temporary { leaf }) => {
            Place::Temporary { leaf: *leaf }
        }
        (a, b) if a == b => a.clone(),
        _ => Place::Unknown,
    };
    let mut parameters = left.parameters;
    merge_parameter_paths(&mut parameters, &right.parameters);
    let owned_depth = if place == Place::Owned {
        left.owned_depth.min(right.owned_depth)
    } else {
        0
    };
    let literal = if left.literal == right.literal {
        left.literal
    } else {
        None
    };
    Origin {
        place,
        parameters,
        value_kind: if left.value_kind == right.value_kind {
            left.value_kind
        } else {
            ValueKind::Unknown
        },
        owned_depth,
        literal,
        scratch: left.scratch || right.scratch,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Effects {
    creates: ParameterPaths,
    returns: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Finding {
    pub(super) file: String,
    pub(super) line: usize,
    pub(super) function: String,
    pub(super) reason: String,
}

#[derive(Default)]
pub(super) struct ScanReport {
    pub(super) files: usize,
    pub(super) functions: usize,
    pub(super) findings: Vec<Finding>,
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn binding(pattern: &syn::Pat) -> Option<String> {
    match pattern {
        syn::Pat::Ident(p) => Some(p.ident.to_string()),
        syn::Pat::Type(p) => binding(&p.pat),
        _ => None,
    }
}

fn cfg_mentions_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") || list.path.is_ident("any") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|items| items.iter().any(cfg_mentions_test)),
        _ => false,
    }
}

fn cfg_guaranteed_for_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("any") || list.path.is_ident("all") => {
            let Ok(items) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            if list.path.is_ident("any") {
                items.iter().any(cfg_guaranteed_for_test)
            } else {
                items.iter().all(cfg_guaranteed_for_test)
            }
        }
        _ => false,
    }
}
fn conditional_cfg(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("cfg_attr")
            || (attribute.path().is_ident("cfg")
                && !attribute
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_guaranteed_for_test(&meta)))
    })
}

fn test_attributes(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Meta>()
                    .is_ok_and(|m| cfg_mentions_test(&m)))
    })
}

fn test_path(path: &str) -> bool {
    path.split('/')
        .any(|part| part == "tests" || part == "core_tests")
        || path.ends_with("_test.rs")
        || path.ends_with("_tests.rs")
        || path.ends_with("/tests.rs")
        || path.ends_with("/test_utils.rs")
        || path.ends_with("/test_support.rs")
}

fn directory_field(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Reference(e) => directory_field(&e.expr),
        syn::Expr::Field(e) if matches!(&*e.base, syn::Expr::Path(p) if p.path.is_ident("self")) => {
            Some(match &e.member {
                syn::Member::Named(i) => i.to_string(),
                syn::Member::Unnamed(i) => i.index.to_string(),
            })
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FunctionId {
    file: String,
    crate_name: String,
    scope: Vec<String>,
    module: Vec<String>,
    owner: Option<String>,
    trait_name: Option<String>,
    conditional: bool,
    name: String,
    line: usize,
    column: usize,
}

impl FunctionId {
    fn body_scope(&self) -> Vec<String> {
        let mut scope = self.scope.clone();
        scope.push(function_marker(&self.name, self.line, self.column));
        scope
    }
    fn item_path(&self) -> Vec<String> {
        let mut path = self.module.clone();
        if let Some(owner) = &self.owner {
            path.push(owner.clone());
        }
        path.push(self.name.clone());
        path
    }
    fn module_item(&self) -> bool {
        self.scope.iter().all(|part| !part.starts_with("<fn:"))
    }
}

struct Function<'ast> {
    id: FunctionId,
    arguments: Vec<Option<String>>,
    block: &'ast syn::Block,
    future_owned: BTreeSet<(usize, usize)>,
    returns_owner: bool,
    static_names: Rc<FxHashSet<String>>,
    imports: Rc<FxHashMap<String, Vec<String>>>,
    relative_constructor_calls: BTreeSet<(usize, usize)>,
    async_function: bool,
}

type CallScopeBuckets<'a> = FxHashMap<&'a [String], FxHashMap<&'a str, SmallVec<[usize; 2]>>>;

/// Immutable index built once per fixed-point solve; every bucket preserves
/// ascending `FunctionId` order to match the original `BTreeMap` policy.
#[derive(Default)]
struct CallIndex<'a> {
    lexical: FxHashMap<&'a str, CallScopeBuckets<'a>>,
    items: FxHashMap<&'a str, FxHashMap<Vec<String>, SmallVec<[usize; 2]>>>,
    crates: FxHashSet<&'a str>,
}

impl<'a> CallIndex<'a> {
    fn new(functions: &'a [Function<'a>]) -> Self {
        let mut index = Self::default();
        for (idx, function) in functions.iter().enumerate() {
            let id = &function.id;
            index
                .lexical
                .entry(id.file.as_str())
                .or_default()
                .entry(id.scope.as_slice())
                .or_default()
                .entry(id.name.as_str())
                .or_default()
                .push(idx);
            if id.module_item() {
                index
                    .items
                    .entry(id.crate_name.as_str())
                    .or_default()
                    .entry(id.item_path())
                    .or_default()
                    .push(idx);
            }
            index.crates.insert(id.crate_name.as_str());
        }
        for scopes in index.lexical.values_mut() {
            for names in scopes.values_mut() {
                for bucket in names.values_mut() {
                    if bucket.len() > 1 {
                        bucket.sort_by(|&a, &b| functions[a].id.cmp(&functions[b].id));
                    }
                }
            }
        }
        for paths in index.items.values_mut() {
            for bucket in paths.values_mut() {
                if bucket.len() > 1 {
                    bucket.sort_by(|&a, &b| functions[a].id.cmp(&functions[b].id));
                }
            }
        }
        index
    }

    fn lexical(&self, file: &str, scope: &[String], name: &str) -> &[usize] {
        self.lexical
            .get(file)
            .and_then(|scopes| scopes.get(scope))
            .and_then(|names| names.get(name))
            .map(SmallVec::as_slice)
            .unwrap_or(&[])
    }

    fn items(&self, crate_name: &str, path: &[String]) -> &[usize] {
        self.items
            .get(crate_name)
            .and_then(|paths| paths.get(path))
            .map(SmallVec::as_slice)
            .unwrap_or(&[])
    }
}

fn function_marker(name: &str, line: usize, column: usize) -> String {
    format!("<fn:{name}@{line}:{column}>")
}
fn type_name(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(ty) = ty else {
        return None;
    };
    Some(
        ty.path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
    )
}
fn impl_marker(item: &syn::ItemImpl) -> String {
    let owner = type_name(&item.self_ty).unwrap_or_else(|| "<opaque>".into());
    let trait_name = item.trait_.as_ref().map(|(path, _)| {
        path.segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::")
    });
    format!(
        "<impl:{owner}:{}>",
        trait_name.as_deref().unwrap_or("inherent")
    )
}
fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments.iter().map(|s| s.ident.to_string()).collect()
}

fn use_names(
    tree: &syn::UseTree,
    prefix: Vec<String>,
    imports: &mut FxHashMap<String, Vec<String>>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            let mut prefix = prefix;
            prefix.push(path.ident.to_string());
            use_names(&path.tree, prefix, imports);
        }
        syn::UseTree::Name(name) => {
            let mut target = prefix;
            if name.ident == "self" {
                if let Some(alias) = target.last().cloned() {
                    imports.insert(alias, target);
                }
            } else {
                target.push(name.ident.to_string());
                imports.insert(name.ident.to_string(), target);
            }
        }
        syn::UseTree::Rename(name) => {
            let mut target = prefix;
            target.push(name.ident.to_string());
            imports.insert(name.rename.to_string(), target);
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                use_names(item, prefix.clone(), imports);
            }
        }
        syn::UseTree::Glob(_) => {} // No speculative ownership through a glob import.
    }
}
fn item_imports(items: &[syn::Item]) -> Rc<FxHashMap<String, Vec<String>>> {
    let mut imports = FxHashMap::default();
    for item in items {
        if let syn::Item::Use(item) = item {
            use_names(&item.tree, Vec::new(), &mut imports);
        }
    }
    Rc::new(imports)
}
fn block_has_use(block: &syn::Block) -> bool {
    block
        .stmts
        .iter()
        .any(|statement| matches!(statement, syn::Stmt::Item(syn::Item::Use(_))))
}
fn block_imports(
    block: &syn::Block,
    base: &Rc<FxHashMap<String, Vec<String>>>,
) -> Rc<FxHashMap<String, Vec<String>>> {
    if !block_has_use(block) {
        return Rc::clone(base);
    }
    let mut imports = (**base).clone();
    for statement in &block.stmts {
        if let syn::Stmt::Item(syn::Item::Use(item)) = statement {
            use_names(&item.tree, Vec::new(), &mut imports);
        }
    }
    Rc::new(imports)
}

#[derive(Clone)]
enum CleanupBinding {
    Import { path: Vec<String>, absolute: bool },
    Module(Vec<String>),
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StandardIdentity {
    RemoveDirAll,
    DropTrait,
    RelativeConstructor,
}

impl StandardIdentity {
    fn qualified(self, path: &[String]) -> bool {
        match self {
            Self::RemoveDirAll => path == ["std", "fs", "remove_dir_all"],
            Self::DropTrait => path == ["std", "ops", "Drop"] || path == ["core", "ops", "Drop"],
            Self::RelativeConstructor => path == ["neomacs_test_env", "RelativeTestPath", "new"],
        }
    }
}

fn cleanup_glob(tree: &syn::UseTree) -> bool {
    match tree {
        syn::UseTree::Glob(_) => true,
        syn::UseTree::Path(path) => cleanup_glob(&path.tree),
        syn::UseTree::Group(group) => group.items.iter().any(cleanup_glob),
        syn::UseTree::Name(_) | syn::UseTree::Rename(_) => false,
    }
}

/// Identity-only source index: Drop proof precedes owner/creator summaries.
/// Keep the same module/function/impl scope markers as FunctionId; never use
/// effect summaries (which already depend on this proof) to justify cleanup.
#[derive(Default)]
struct CleanupIndex {
    scope: Vec<String>,
    modules: BTreeSet<Vec<String>>,
    function_bodies: BTreeSet<Vec<String>>,
    bindings: BTreeMap<Vec<String>, BTreeMap<String, Vec<CleanupBinding>>>,
    globs: BTreeSet<Vec<String>>,
    relative_extern_shadowed: bool,
}

fn relative_extern_shadow(syntax: &syn::File) -> bool {
    #[derive(Default)]
    struct ExternShadow(bool);
    impl<'ast> Visit<'ast> for ExternShadow {
        fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
            let name = item
                .rename
                .as_ref()
                .map_or(&item.ident, |(_, name)| name)
                .to_string();
            let original = item.ident.to_string();
            if name.trim_start_matches("r#") == "neomacs_test_env"
                && (original.trim_start_matches("r#") != "neomacs_test_env"
                    || !item.attrs.is_empty())
            {
                self.0 = true;
            }
        }
    }
    let mut shadow = ExternShadow::default();
    shadow.visit_file(syntax);
    shadow.0
}

impl CleanupIndex {
    fn new(module: Vec<String>, syntax: &syn::File) -> Self {
        let mut index = Self {
            scope: module.clone(),
            relative_extern_shadowed: relative_extern_shadow(syntax),
            ..Self::default()
        };
        index.modules.insert(module);
        index.visit_file(syntax);
        index
    }

    fn insert(&mut self, name: String, binding: CleanupBinding) {
        self.bindings
            .entry(self.scope.clone())
            .or_default()
            .entry(name)
            .or_default()
            .push(binding);
    }

    fn item(&mut self, item: &syn::Item) {
        match item {
            syn::Item::Use(item) => {
                let mut imports = FxHashMap::default();
                use_names(&item.tree, Vec::new(), &mut imports);
                // A glob may introduce a shadow not present in this syntax.
                if cleanup_glob(&item.tree) {
                    self.globs.insert(self.scope.clone());
                }
                for (name, mut path) in imports {
                    // `use std::fs::{self as cleanup_fs}` aliases the module,
                    // not an item named `self` beneath it.
                    if path.last().is_some_and(|part| part == "self") {
                        path.pop();
                    }
                    let binding = if item.attrs.is_empty() {
                        CleanupBinding::Import {
                            path,
                            absolute: item.leading_colon.is_some(),
                        }
                    } else {
                        CleanupBinding::Other
                    };
                    self.insert(name, binding);
                }
            }
            syn::Item::Mod(item) => {
                let mut scope = self.scope.clone();
                scope.push(item.ident.to_string());
                let binding = if item.content.is_some() && item.attrs.is_empty() {
                    CleanupBinding::Module(scope)
                } else {
                    CleanupBinding::Other
                };
                self.insert(item.ident.to_string(), binding);
            }
            syn::Item::Fn(item) => self.insert(item.sig.ident.to_string(), CleanupBinding::Other),
            syn::Item::Const(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Static(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Struct(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Enum(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Type(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Trait(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::Union(item) => self.insert(item.ident.to_string(), CleanupBinding::Other),
            syn::Item::ExternCrate(item) => {
                let name = item.rename.as_ref().map_or(&item.ident, |(_, name)| name);
                let binding =
                    if (item.ident == "std" || item.ident == "core") && item.attrs.is_empty() {
                        CleanupBinding::Import {
                            path: vec![item.ident.to_string()],
                            absolute: true,
                        }
                    } else {
                        CleanupBinding::Other
                    };
                self.insert(name.to_string(), binding);
            }
            _ => {}
        }
    }

    fn is_std_cleanup(&self, scope: &[String], path: &syn::Path) -> bool {
        self.function_bodies.contains(scope)
            && self.resolve(
                scope,
                &path_segments(path),
                path.leading_colon.is_some(),
                StandardIdentity::RemoveDirAll,
                &mut BTreeSet::new(),
            )
    }

    fn is_drop_trait(&self, scope: &[String], path: &syn::Path) -> bool {
        self.resolve(
            scope,
            &path_segments(path),
            path.leading_colon.is_some(),
            StandardIdentity::DropTrait,
            &mut BTreeSet::new(),
        )
    }

    fn resolve(
        &self,
        scope: &[String],
        path: &[String],
        absolute: bool,
        identity: StandardIdentity,
        seen: &mut BTreeSet<(Vec<String>, Vec<String>, bool)>,
    ) -> bool {
        if seen.len() >= 32 || !seen.insert((scope.to_vec(), path.to_vec(), absolute)) {
            return false;
        }
        let canonical = identity.qualified(path);
        if identity == StandardIdentity::RelativeConstructor && self.relative_extern_shadowed {
            return false;
        }
        if absolute {
            return canonical;
        }
        let Some(first) = path.first() else {
            return false;
        };
        if ["crate", "self", "super"].contains(&first.as_str()) {
            let mut module = scope.to_vec();
            while !self.modules.contains(&module) {
                if module.pop().is_none() {
                    return false;
                }
            }
            let mut tail = path;
            match first.as_str() {
                "crate" => module.clear(),
                "self" => {}
                _ => {
                    while tail.first().is_some_and(|part| part == "super") {
                        if module.pop().is_none() {
                            return false;
                        }
                        tail = &tail[1..];
                    }
                }
            }
            if first != "super" {
                tail = &tail[1..];
            }
            return self.modules.contains(&module)
                && self.resolve(&module, tail, false, identity, seen);
        }
        let mut current = scope.to_vec();
        loop {
            if let Some(candidates) = self
                .bindings
                .get(&current)
                .and_then(|items| items.get(first))
            {
                return candidates.len() == 1
                    && match &candidates[0] {
                        CleanupBinding::Import {
                            path: target,
                            absolute,
                        } => {
                            let mut expanded = target.clone();
                            expanded.extend_from_slice(&path[1..]);
                            self.resolve(&current, &expanded, *absolute, identity, seen)
                        }
                        CleanupBinding::Module(module) => {
                            self.resolve(module, &path[1..], false, identity, seen)
                        }
                        CleanupBinding::Other => false,
                    };
            }
            if self.globs.contains(&current) {
                return false;
            }
            if self.modules.contains(&current) {
                break;
            }
            if current.pop().is_none() {
                return false;
            }
        }
        // Prelude Drop is valid only after lexical declarations/imports/globs
        // have failed to shadow or obscure the actual destructor trait.
        canonical || (identity == StandardIdentity::DropTrait && path == ["Drop"])
    }
}

fn relative_constructor_calls(
    identities: &CleanupIndex,
    scope: &[String],
    block: &syn::Block,
    unqualified_free_function: bool,
) -> BTreeSet<(usize, usize)> {
    struct Calls<'a> {
        identities: &'a CleanupIndex,
        scope: &'a [String],
        positions: BTreeSet<(usize, usize)>,
        block_depth: usize,
        unqualified_free_function: bool,
    }
    impl<'ast> Visit<'ast> for Calls<'_> {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = &*call.func
                && (path.path.leading_colon.is_some()
                    || (self.unqualified_free_function && self.block_depth == 1))
                && self.identities.resolve(
                    self.scope,
                    &path_segments(&path.path),
                    path.path.leading_colon.is_some(),
                    StandardIdentity::RelativeConstructor,
                    &mut BTreeSet::new(),
                )
            {
                let start = call.span().start();
                self.positions.insert((start.line, start.column));
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_block(&mut self, block: &'ast syn::Block) {
            self.block_depth += 1;
            visit::visit_block(self, block);
            self.block_depth -= 1;
        }
    }
    let mut calls = Calls {
        identities,
        scope,
        positions: BTreeSet::new(),
        block_depth: 0,
        unqualified_free_function,
    };
    calls.visit_block(block);
    calls.positions
}

impl<'ast> Visit<'ast> for CleanupIndex {
    fn visit_file(&mut self, file: &'ast syn::File) {
        for item in &file.items {
            self.item(item);
        }
        visit::visit_file(self, file);
    }
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.scope.push(item.ident.to_string());
        self.modules.insert(self.scope.clone());
        if let Some((_, items)) = &item.content {
            for item in items {
                self.item(item);
            }
        }
        visit::visit_item_mod(self, item);
        self.scope.pop();
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.scope.push(impl_marker(item));
        visit::visit_item_impl(self, item);
        self.scope.pop();
    }
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_item_fn(self, item);
        self.scope.pop();
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_impl_item_fn(self, item);
        self.scope.pop();
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        // Only a function/method's actual body owns this FunctionId scope.
        // Nested expression blocks and closures must not hoist their imports
        // into it. Items declared directly here still have lexical identities.
        self.function_bodies.insert(self.scope.clone());
        for statement in &block.stmts {
            if let syn::Stmt::Item(item) = statement {
                self.item(item);
            }
        }
        for statement in &block.stmts {
            if let syn::Stmt::Item(item) = statement {
                self.visit_item(item);
            }
        }
    }

    fn visit_expr(&mut self, _: &'ast syn::Expr) {}

    // Trait-default bodies have no FunctionId scope in the existing collector;
    // their nested items cannot supply proof for an enclosing module either.
    fn visit_item_trait(&mut self, _: &'ast syn::ItemTrait) {}
}

// Only an unconditional direct Drop operation proves this narrow convention.
// A cleanup mentioned in another type, nested helper or unused closure is not proof.
fn direct_drop_field(
    expr: &syn::Expr,
    cleanup: &CleanupIndex,
    scope: &[String],
    locals: &BTreeSet<String>,
) -> Option<String> {
    match expr {
        syn::Expr::Call(call)
            if matches!(&*call.func, syn::Expr::Path(path)
            if !(path.path.segments.len() == 1 && path.path.get_ident().is_some_and(|name| locals.contains(&name.to_string())))
                && cleanup.is_std_cleanup(scope, &path.path)) =>
        {
            call.args.first().and_then(directory_field)
        }
        syn::Expr::MethodCall(call)
            if ["ok", "unwrap", "expect"].contains(&call.method.to_string().as_str()) =>
        {
            direct_drop_field(&call.receiver, cleanup, scope, locals)
        }
        syn::Expr::Try(expr) => direct_drop_field(&expr.expr, cleanup, scope, locals),
        syn::Expr::Paren(expr) => direct_drop_field(&expr.expr, cleanup, scope, locals),
        syn::Expr::Group(expr) => direct_drop_field(&expr.expr, cleanup, scope, locals),
        _ => None,
    }
}
// A direct cleanup after a conditional early return is not unconditional.
// Ignore returns inside nested functions/closures; they do not exit Drop.
#[derive(Default)]
struct DropExit(bool);
impl<'ast> Visit<'ast> for DropExit {
    fn visit_expr_return(&mut self, _: &'ast syn::ExprReturn) {
        self.0 = true;
    }
    fn visit_item(&mut self, _: &'ast syn::Item) {}
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
}

#[derive(Default)]
struct CleanupLocals(BTreeSet<String>);

impl<'ast> Visit<'ast> for CleanupLocals {
    fn visit_pat_ident(&mut self, pattern: &'ast syn::PatIdent) {
        self.0.insert(pattern.ident.to_string());
        visit::visit_pat_ident(self, pattern);
    }
}

fn drop_fields(block: &syn::Block, cleanup: &CleanupIndex, scope: &[String]) -> BTreeSet<String> {
    let mut fields = BTreeSet::new();
    let mut locals = CleanupLocals::default();
    for statement in &block.stmts {
        let mut exits = DropExit::default();
        exits.visit_stmt(statement);
        if exits.0 {
            break;
        }
        let field = match statement {
            syn::Stmt::Local(local) => local
                .init
                .as_ref()
                .and_then(|init| direct_drop_field(&init.expr, cleanup, scope, &locals.0)),
            syn::Stmt::Expr(expr, _) => direct_drop_field(expr, cleanup, scope, &locals.0),
            _ => None,
        };
        if let Some(field) = field {
            fields.insert(field);
        }
        if let syn::Stmt::Local(local) = statement {
            locals.visit_pat(&local.pat);
        }
    }
    fields
}

fn returned_bindings(expr: &syn::Expr, fields: &BTreeSet<String>) -> BTreeSet<String> {
    let mut bindings = BTreeSet::new();
    match expr {
        syn::Expr::Call(call) if matches!(&*call.func, syn::Expr::Path(path) if path.path.is_ident("Self")) => {
            for (index, value) in call.args.iter().enumerate() {
                if fields.contains(&index.to_string()) {
                    if let syn::Expr::Path(path) = value {
                        if let Some(name) = path.path.get_ident() {
                            bindings.insert(name.to_string());
                        }
                    }
                }
            }
        }
        syn::Expr::Struct(expr) if expr.path.is_ident("Self") => {
            for field in &expr.fields {
                let name = match &field.member {
                    syn::Member::Named(name) => name.to_string(),
                    syn::Member::Unnamed(index) => index.index.to_string(),
                };
                if fields.contains(&name) {
                    if let syn::Expr::Path(path) = &field.expr {
                        if let Some(name) = path.path.get_ident() {
                            bindings.insert(name.to_string());
                        }
                    }
                }
            }
        }
        syn::Expr::Paren(expr) => return returned_bindings(&expr.expr, fields),
        syn::Expr::Group(expr) => return returned_bindings(&expr.expr, fields),
        syn::Expr::Return(expr) => {
            if let Some(expr) = &expr.expr {
                return returned_bindings(expr, fields);
            }
        }
        _ => {}
    }
    bindings
}

type DropKey = (Vec<String>, String);
#[derive(Default)]
struct ScopeFacts {
    scope: Vec<String>,
    cleanup: CleanupIndex,
    drops: BTreeMap<DropKey, BTreeSet<String>>,
    statics: BTreeMap<Vec<String>, BTreeSet<String>>,
}
impl<'ast> Visit<'ast> for ScopeFacts {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.scope.push(item.ident.to_string());
        visit::visit_item_mod(self, item);
        self.scope.pop();
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if item
            .trait_
            .as_ref()
            .is_some_and(|(path, _)| self.cleanup.is_drop_trait(&self.scope, path))
        {
            if let Some(owner) = type_name(&item.self_ty) {
                for method in &item.items {
                    if let syn::ImplItem::Fn(method) = method {
                        if method.sig.ident == "drop"
                            && item.attrs.is_empty()
                            && method.attrs.is_empty()
                        {
                            let mut scope = self.scope.clone();
                            scope.push(impl_marker(item));
                            scope.push(function_marker(
                                &method.sig.ident.to_string(),
                                method.sig.span().start().line,
                                method.sig.span().start().column,
                            ));
                            self.drops.insert(
                                (self.scope.clone(), owner.clone()),
                                drop_fields(&method.block, &self.cleanup, &scope),
                            );
                        }
                    }
                }
            }
        }
        self.scope.push(impl_marker(item));
        visit::visit_item_impl(self, item);
        self.scope.pop();
    }
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_item_fn(self, item);
        self.scope.pop();
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_impl_item_fn(self, item);
        self.scope.pop();
    }
    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.statics
            .entry(self.scope.clone())
            .or_default()
            .insert(item.ident.to_string());
        visit::visit_item_static(self, item);
    }
}

struct Collector<'ast> {
    file: String,
    crate_name: String,
    enabled: bool,
    conditional: bool,
    has_relative_test_path: bool,
    scope: Vec<String>,
    module: Vec<String>,
    owner: Option<String>,
    trait_name: Option<String>,
    owner_fields: BTreeSet<String>,
    facts: ScopeFacts,
    empty_statics: Rc<FxHashSet<String>>,
    imports: Rc<FxHashMap<String, Vec<String>>>,
    functions: Vec<Function<'ast>>,
}
impl<'ast> Collector<'ast> {
    fn add(&mut self, signature: &syn::Signature, block: &'ast syn::Block) {
        let line = signature.span().start().line;
        let mut body_scope = self.scope.clone();
        body_scope.push(function_marker(
            &signature.ident.to_string(),
            line,
            signature.span().start().column,
        ));
        let static_names = if self.facts.statics.is_empty() {
            Rc::clone(&self.empty_statics)
        } else {
            let mut names_set = FxHashSet::default();
            for depth in self.module.len()..=body_scope.len() {
                if let Some(names) = self.facts.statics.get(&body_scope[..depth]) {
                    names_set.extend(names.iter().cloned());
                }
            }
            if names_set.is_empty() {
                Rc::clone(&self.empty_statics)
            } else {
                Rc::new(names_set)
            }
        };
        let returned_owners = if self.owner_fields.is_empty() {
            BTreeSet::new()
        } else {
            block
                .stmts
                .last()
                .and_then(|statement| match statement {
                    syn::Stmt::Expr(expr, _) => Some(returned_bindings(expr, &self.owner_fields)),
                    _ => None,
                })
                .unwrap_or_default()
        };
        // A tail Self expression resolves to the last declaration in this
        // function block, never a same-named binding in an inner block.
        let future_owned = if returned_owners.is_empty() {
            BTreeSet::new()
        } else {
            let mut owner_declarations = BTreeMap::new();
            for statement in &block.stmts {
                if let syn::Stmt::Local(local) = statement {
                    if let Some(name) = binding(&local.pat) {
                        if returned_owners.contains(&name) {
                            let start = local.pat.span().start();
                            owner_declarations.insert(name, (start.line, start.column));
                        }
                    }
                }
            }
            owner_declarations.into_values().collect()
        };
        let imports = block_imports(block, &self.imports);
        let relative_constructor_calls = if self.has_relative_test_path {
            relative_constructor_calls(
                &self.facts.cleanup,
                &body_scope,
                block,
                self.owner.is_none() && signature.generics.params.is_empty(),
            )
        } else {
            BTreeSet::new()
        };
        self.functions.push(Function {
            id: FunctionId {
                file: self.file.clone(),
                crate_name: self.crate_name.clone(),
                scope: self.scope.clone(),
                module: self.module.clone(),
                owner: self.owner.clone(),
                trait_name: self.trait_name.clone(),
                conditional: self.conditional,
                name: signature.ident.to_string(),
                line,
                column: signature.span().start().column,
            },
            arguments: signature
                .inputs
                .iter()
                .map(|argument| match argument {
                    syn::FnArg::Typed(arg) => binding(&arg.pat),
                    syn::FnArg::Receiver(_) => Some("self".into()),
                })
                .collect(),
            block,
            returns_owner: !returned_owners.is_empty(),
            future_owned,
            static_names,
            imports,
            relative_constructor_calls,
            async_function: signature.asyncness.is_some(),
        });
    }
}
impl<'ast> Visit<'ast> for Collector<'ast> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let enabled = self.enabled;
        let conditional = self.conditional;
        self.conditional |= conditional_cfg(&item.attrs);
        self.enabled |= test_attributes(&item.attrs);
        let imports = Rc::clone(&self.imports);
        self.imports = if let Some((_, items)) = &item.content {
            item_imports(items)
        } else {
            Rc::new(FxHashMap::default())
        };
        let owner = self.owner.take();
        let trait_name = self.trait_name.take();
        let fields = std::mem::take(&mut self.owner_fields);
        self.scope.push(item.ident.to_string());
        self.module.push(item.ident.to_string());
        visit::visit_item_mod(self, item);
        self.scope.pop();
        self.module.pop();
        self.imports = imports;
        self.owner = owner;
        self.trait_name = trait_name;
        self.owner_fields = fields;
        self.enabled = enabled;
        self.conditional = conditional;
    }
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let enabled = self.enabled;
        let conditional = self.conditional;
        self.conditional |= conditional_cfg(&item.attrs);
        self.enabled |= test_attributes(&item.attrs);
        // A nested free function cannot inherit an enclosing impl's Self owner.
        let owner = self.owner.take();
        let trait_name = self.trait_name.take();
        let fields = std::mem::take(&mut self.owner_fields);
        if self.enabled {
            self.add(&item.sig, &item.block);
        }
        let imports = Rc::clone(&self.imports);
        self.imports = block_imports(&item.block, &self.imports);
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_item_fn(self, item);
        self.scope.pop();
        self.imports = imports;
        self.owner = owner;
        self.trait_name = trait_name;
        self.owner_fields = fields;
        self.enabled = enabled;
        self.conditional = conditional;
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let enabled = self.enabled;
        let conditional = self.conditional;
        self.conditional |= conditional_cfg(&item.attrs);
        self.enabled |= test_attributes(&item.attrs);
        let owner = self.owner.clone();
        let trait_name = self.trait_name.clone();
        let fields = std::mem::take(&mut self.owner_fields);
        self.owner = type_name(&item.self_ty);
        self.trait_name = item.trait_.as_ref().map(|(path, _)| path_name(path));
        self.owner_fields = self
            .owner
            .as_ref()
            .and_then(|owner| self.facts.drops.get(&(self.scope.clone(), owner.clone())))
            .cloned()
            .unwrap_or_default();
        self.scope.push(impl_marker(item));
        visit::visit_item_impl(self, item);
        self.scope.pop();
        self.owner = owner;
        self.trait_name = trait_name;
        self.owner_fields = fields;
        self.enabled = enabled;
        self.conditional = conditional;
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let enabled = self.enabled;
        let conditional = self.conditional;
        self.conditional |= conditional_cfg(&item.attrs);
        self.enabled |= test_attributes(&item.attrs);
        if self.enabled {
            self.add(&item.sig, &item.block);
        }
        let imports = Rc::clone(&self.imports);
        self.imports = block_imports(&item.block, &self.imports);
        self.scope.push(function_marker(
            &item.sig.ident.to_string(),
            item.sig.span().start().line,
            item.sig.span().start().column,
        ));
        visit::visit_impl_item_fn(self, item);
        self.scope.pop();
        self.imports = imports;
        self.enabled = enabled;
        self.conditional = conditional;
    }
}
fn file_module(file: &str) -> Vec<String> {
    let parts: Vec<_> = file.split('/').collect();
    let Some(src) = parts.iter().position(|part| *part == "src") else {
        return Vec::new();
    };
    let mut module: Vec<_> = parts[src + 1..]
        .iter()
        .map(|part| part.to_string())
        .collect();
    if let Some(last) = module.last_mut() {
        *last = last.trim_end_matches(".rs").to_owned();
    }
    if module
        .last()
        .is_some_and(|last| ["lib", "main", "mod"].contains(&last.as_str()))
    {
        module.pop();
    }
    module
}
fn source_crate_name(file: &str) -> String {
    file.split('/')
        .nth(1)
        .unwrap_or("fixture")
        .replace('-', "_")
}

fn collect_parsed_file<'ast>(
    file: &str,
    source: &str,
    syntax: &'ast syn::File,
    crate_extern_shadow: bool,
) -> Vec<Function<'ast>> {
    let crate_name = source_crate_name(file);
    let module = file_module(file);
    let has_relative_test_path = source.contains("RelativeTestPath");
    let has_drop_cleanup = source.contains("Drop") && source.contains("remove_dir_all");
    let needs_cleanup = has_relative_test_path || has_drop_cleanup;
    let cleanup = if needs_cleanup {
        let mut idx = CleanupIndex::new(module.clone(), syntax);
        idx.relative_extern_shadowed |= crate_extern_shadow;
        idx
    } else {
        CleanupIndex::default()
    };
    let mut facts = ScopeFacts {
        scope: module.clone(),
        cleanup,
        ..ScopeFacts::default()
    };
    if has_drop_cleanup || source.contains("static") {
        facts.visit_file(syntax);
    }
    let mut collector = Collector {
        file: file.into(),
        enabled: crate_name.ends_with("_tests")
            || crate_name.ends_with("_test_support")
            || test_path(file)
            || test_attributes(&syntax.attrs),
        crate_name,
        has_relative_test_path,
        scope: module.clone(),
        module,
        owner: None,
        trait_name: None,
        conditional: conditional_cfg(&syntax.attrs),
        owner_fields: BTreeSet::new(),
        facts,
        empty_statics: Rc::new(FxHashSet::default()),
        imports: item_imports(&syntax.items),
        functions: Vec::new(),
    };
    collector.visit_file(syntax);
    collector.functions
}

fn temp_literal(text: &str) -> Option<bool> {
    let mut value = text;
    while let Some(rest) = value.strip_prefix("../") {
        value = rest;
    }
    let value = value.strip_prefix("./").unwrap_or(value);
    if value == "tmp" || value == "/tmp" {
        Some(false)
    } else if value.starts_with("tmp/") || value.starts_with("/tmp/") {
        Some(true)
    } else {
        None
    }
}

fn literal_origin(text: String) -> Origin {
    let mut origin = Origin::at(
        temp_literal(&text)
            .map(|leaf| Place::Temporary { leaf })
            .unwrap_or(Place::Unknown),
    );
    origin.literal = Some(text);
    origin.value_kind = ValueKind::CopiedPath;
    origin
}

fn unowned(mut origin: Origin) -> Origin {
    origin.place = Place::Unowned;
    origin.value_kind = ValueKind::CopiedPath;
    origin.owned_depth = 0;
    origin.literal = None;
    for steps in origin.parameters.values_mut() {
        *steps = None;
    }
    origin
}

fn stepped_origin(mut origin: Origin, steps: PathSteps) -> Origin {
    for previous in origin.parameters.values_mut().flatten() {
        *previous = previous.then(steps);
    }
    if origin.place == Place::Owned {
        let Some(depth) = origin.owned_depth.checked_sub(steps.parents) else {
            return unowned(origin);
        };
        origin.owned_depth = depth + steps.children;
        origin.literal = None;
    } else if matches!(origin.place, Place::Temporary { .. }) {
        if steps.parents > 0 {
            return unowned(origin);
        }
        if steps.children > 0 {
            origin.place = Place::Temporary { leaf: true };
        }
    }
    origin
}

fn parameter_origin(origin: Origin, steps: Option<PathSteps>) -> Origin {
    match steps {
        Some(steps) => stepped_origin(origin, steps),
        None => unowned(origin),
    }
}

fn parent_origin(mut origin: Origin) -> Origin {
    origin.value_kind = ValueKind::CopiedPath;
    if let Some(literal) = &origin.literal {
        let mut parent = PathBuf::from(literal);
        parent.pop();
        origin.literal = Some(parent.to_string_lossy().into_owned());
    }
    stepped_origin(
        origin,
        PathSteps {
            parents: 1,
            children: 0,
        },
    )
}

fn relative_literal(origin: &Origin) -> Option<&str> {
    let literal = origin.literal.as_deref()?;
    (!Path::new(literal).components().any(|component| {
        matches!(
            component,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        )
    }))
    .then_some(literal)
}

fn constructed_path(mut argument: Origin) -> Origin {
    argument.value_kind = ValueKind::CopiedPath;
    if argument.place == Place::Owned
        || matches!(argument.place, Place::Temporary { leaf: false })
        || relative_literal(&argument).is_some()
        || (argument.place == Place::Unknown && !argument.parameters.is_empty())
    {
        argument
    } else {
        unowned(argument)
    }
}

fn joined_origin(mut receiver: Origin, argument: &Origin) -> Origin {
    receiver.value_kind = ValueKind::CopiedPath;
    merge_parameter_paths(&mut receiver.parameters, &argument.parameters);
    receiver.scratch |= argument.scratch;
    if argument.place == Place::Relative {
        // The shared validator rejects roots, prefixes, parents and empty/dot
        // paths. One child is a conservative minimum, not an exact depth.
        return stepped_origin(
            receiver,
            PathSteps {
                parents: 0,
                children: 1,
            },
        );
    }
    // An already owned operand is itself a proved scoped path copy.
    if argument.place == Place::Owned {
        let mut value = argument.clone();
        value.value_kind = ValueKind::CopiedPath;
        merge_parameter_paths(&mut value.parameters, &receiver.parameters);
        value.scratch |= receiver.scratch;
        return value;
    }
    let Some(literal) = relative_literal(argument) else {
        return unowned(receiver);
    };
    if receiver.place == Place::Owned || !receiver.parameters.is_empty() {
        let mut steps = PathSteps::default();
        for component in Path::new(literal).components() {
            match component {
                std::path::Component::ParentDir => {
                    steps = steps.then(PathSteps {
                        parents: 1,
                        children: 0,
                    });
                }
                std::path::Component::Normal(_) => {
                    steps = steps.then(PathSteps {
                        parents: 0,
                        children: 1,
                    });
                }
                std::path::Component::CurDir => {}
                std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                    return unowned(receiver);
                }
            }
        }
        return stepped_origin(receiver, steps);
    }
    if receiver.place == Place::Unowned {
        return receiver;
    }
    receiver.literal = receiver
        .literal
        .as_ref()
        .map(|base| Path::new(base).join(literal).to_string_lossy().into_owned());
    if let Place::Temporary { leaf } = argument.place {
        receiver.place = Place::Temporary { leaf };
    } else if matches!(receiver.place, Place::Temporary { .. }) {
        receiver.place = Place::Temporary { leaf: true };
    }
    receiver
}

fn renamed_origin(receiver: Origin, argument: &Origin) -> Origin {
    if argument.place == Place::Owned {
        return joined_origin(receiver, argument);
    }
    joined_origin(parent_origin(receiver), argument)
}

// Resolve only simple, exact substitutions. Unknown values or formatting
// directives cannot prove that an operand stays relative, so fail closed.
fn formatted_literal(
    template: &str,
    arguments: &[Origin],
    locals: &FxHashMap<String, Origin>,
) -> Option<String> {
    let mut result = String::new();
    let mut positional = 0;
    let mut chars = template.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                result.push('{');
            }
            '{' => {
                let mut key = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        character => key.push(character),
                    }
                }
                let value = if key.is_empty() {
                    let value = arguments.get(positional);
                    positional += 1;
                    value
                } else if let Ok(index) = key.parse::<usize>() {
                    arguments.get(index)
                } else {
                    locals.get(&key)
                }?;
                result.push_str(value.literal.as_deref()?);
            }
            '}' => {
                if chars.next() != Some('}') {
                    return None;
                }
                result.push('}');
            }
            character => result.push(character),
        }
    }
    Some(result)
}

fn formatted_origin(values: &[Origin], locals: &FxHashMap<String, Origin>) -> Origin {
    if let Some(template) = values.first().and_then(|value| value.literal.as_deref()) {
        if template == "{}" && values.len() == 2 {
            return constructed_path(values[1].clone());
        }
        if let Some(key) = template
            .strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
        {
            if let Some(value) = locals.get(key) {
                return constructed_path(value.clone());
            }
        }
        if let Some(suffix) = template.strip_prefix("{}") {
            if let Some(owner) = values.get(1).filter(|value| value.place == Place::Owned) {
                if let Some(suffix) = formatted_literal(suffix, &values[2..], locals) {
                    // Concatenation inserts a separator after the existing owned
                    // path; it does not replace that path like PathBuf::push.
                    if suffix.starts_with('/') || suffix.starts_with(std::path::MAIN_SEPARATOR) {
                        let relative = suffix.trim_start_matches(|character| {
                            character == '/' || character == std::path::MAIN_SEPARATOR
                        });
                        return joined_origin(owner.clone(), &literal_origin(relative.into()));
                    }
                }
            }
        }
        if let Some(literal) = formatted_literal(template, &values[1..], locals) {
            return constructed_path(literal_origin(literal));
        }
    }
    let mut result = Origin::default();
    for value in values {
        merge_parameter_paths(&mut result.parameters, &value.parameters);
        result.scratch |= value.scratch;
    }
    unowned(result)
}

fn macro_tokens_only_literals(tokens: &proc_macro2::TokenStream) -> bool {
    tokens.clone().into_iter().all(|tree| match tree {
        proc_macro2::TokenTree::Literal(_) => true,
        proc_macro2::TokenTree::Group(group) => macro_tokens_only_literals(&group.stream()),
        _ => false,
    })
}

struct Analyzer<'a> {
    function: &'a Function<'a>,
    functions: &'a [Function<'a>],
    registry: &'a CallIndex<'a>,
    effects_table: &'a [Effects],
    deps: Option<&'a mut Vec<usize>>,
    locals: FxHashMap<String, Origin>,
    effects: Effects,
    findings: Vec<Finding>,
    static_initializer: bool,
    explicit_returns: Vec<Origin>,
}

impl<'a> Analyzer<'a> {
    fn new(
        function: &'a Function<'a>,
        functions: &'a [Function<'a>],
        registry: &'a CallIndex<'a>,
        effects_table: &'a [Effects],
        deps: Option<&'a mut Vec<usize>>,
    ) -> Self {
        let mut locals = FxHashMap::default();
        for (n, name) in function.arguments.iter().enumerate() {
            if let Some(name) = name {
                locals.insert(
                    name.clone(),
                    Origin {
                        place: Place::Unknown,
                        parameters: BTreeMap::from([(n, Some(PathSteps::default()))]),
                        value_kind: ValueKind::Unknown,
                        owned_depth: 0,
                        literal: None,
                        scratch: false,
                    },
                );
            }
        }
        Self {
            function,
            functions,
            registry,
            effects_table,
            deps,
            locals,
            effects: Effects::default(),
            findings: Vec::new(),
            static_initializer: false,
            explicit_returns: Vec::new(),
        }
    }
    fn record_dep(&mut self, idx: usize) {
        if let Some(deps) = self.deps.as_deref_mut() {
            deps.push(idx);
        }
    }
    fn finding(&mut self, expr: &syn::Expr, reason: &str) {
        self.findings.push(Finding {
            file: self.function.id.file.clone(),
            line: expr.span().start().line,
            function: self.function.id.name.clone(),
            reason: reason.into(),
        });
    }
    fn create(&mut self, expr: &syn::Expr, value: &Origin) {
        merge_creation_paths(&mut self.effects.creates, &value.parameters);
        if value.raw_leaf() {
            self.finding(expr, "unowned temporary path reaches a filesystem creation; retain TestScratchDir or DiagnosticScratchDir");
        }
    }
    fn expanded_path(&self, path: &syn::Path) -> Vec<String> {
        let mut segments = path_segments(path);
        if let Some(first) = segments.first() {
            if let Some(import) = self.function.imports.get(first) {
                let mut expanded = import.clone();
                expanded.extend(segments.into_iter().skip(1));
                segments = expanded;
            }
        }
        segments
    }
    fn local_effects(&mut self, name: &str) -> Option<Effects> {
        let mut scope = self.function.id.body_scope();
        loop {
            // Associated functions require Self/Type qualification; a bare call
            // may still resolve a nested helper or module-level free function.
            if !scope.last().is_some_and(|part| part.starts_with("<impl:")) {
                let matches = self.registry.lexical(&self.function.id.file, &scope, name);
                if !matches.is_empty() {
                    for &idx in matches {
                        self.record_dep(idx);
                    }
                    return Some(merge_effects(
                        matches.iter().map(|&idx| &self.effects_table[idx]),
                    ));
                }
            }
            if scope.len() <= self.function.id.module.len() {
                return None;
            }
            scope.pop();
        }
    }
    fn effect(&mut self, path: &syn::Path) -> Option<Effects> {
        let original = path_segments(path);
        if original.len() == 1 {
            if let Some(effect) = self.local_effects(&original[0]) {
                return Some(effect);
            }
        }
        let from_import = original
            .first()
            .is_some_and(|name| self.function.imports.contains_key(name));
        let mut target = self.expanded_path(path);
        let first = target.first()?.clone();
        if first == "Self" {
            let mut scope = self.function.id.scope.clone();
            while scope.last().is_some_and(|part| part.starts_with("<fn:")) {
                scope.pop();
            }
            let name = target.last()?;
            let matches = self.registry.lexical(&self.function.id.file, &scope, name);
            if matches.is_empty() {
                return None;
            }
            for &idx in matches {
                self.record_dep(idx);
            }
            return Some(merge_effects(
                matches.iter().map(|&idx| &self.effects_table[idx]),
            ));
        }
        let mut crate_name = self.function.id.crate_name.clone();
        let mut module = self.function.id.module.clone();
        if first == "crate" {
            module.clear();
            target.remove(0);
        } else if first == "self" {
            target.remove(0);
        } else if first == "super" {
            while target.first().is_some_and(|part| part == "super") {
                module.pop();
                target.remove(0);
            }
        } else if self.registry.crates.contains(first.as_str()) {
            crate_name = first.clone();
            module.clear();
            target.remove(0);
        }
        if from_import && !["crate", "self", "super"].contains(&first.as_str()) {
            module.clear();
        }
        module.extend(target);
        let matches = self.registry.items(&crate_name, &module);
        if matches.is_empty() {
            return None;
        }
        // Prefer an inherent impl if present; otherwise trait ambiguity is
        // deliberately conservative, never "last return wins".
        let has_inherent = matches.iter().any(|&idx| {
            let id = &self.functions[idx].id;
            id.trait_name.is_none() && !id.conditional
        });
        let mut selected: SmallVec<[usize; 2]> = SmallVec::new();
        for &idx in matches {
            let id = &self.functions[idx].id;
            if !has_inherent || id.trait_name.is_none() {
                selected.push(idx);
                self.record_dep(idx);
            }
        }
        (!selected.is_empty())
            .then(|| merge_effects(selected.iter().map(|&idx| &self.effects_table[idx])))
    }
    fn block(&mut self, block: &syn::Block) -> Origin {
        let mut result = Origin::default();
        // Capture each outer binding when its first shadow is introduced,
        // after initializer effects. Earlier assignments must survive exit.
        let mut declared: FxHashMap<String, Option<Origin>> = FxHashMap::default();
        for statement in &block.stmts {
            match statement {
                syn::Stmt::Local(local) => {
                    if let Some(init) = &local.init {
                        let mut value = self.expr(&init.expr);
                        if let Some(name) = binding(&local.pat) {
                            let start = local.pat.span().start();
                            if self
                                .function
                                .future_owned
                                .contains(&(start.line, start.column))
                            {
                                value = Origin::at(Place::Owned);
                            }
                            declared
                                .entry(name.clone())
                                .or_insert_with(|| self.locals.get(&name).cloned());
                            self.locals.insert(name, value);
                        }
                    }
                }
                syn::Stmt::Expr(expr, semi) => {
                    let value = self.expr(expr);
                    if semi.is_none() {
                        result = value;
                    }
                }
                syn::Stmt::Macro(statement) => {
                    self.expr(&syn::Expr::Macro(syn::ExprMacro {
                        attrs: statement.attrs.clone(),
                        mac: statement.mac.clone(),
                    }));
                }
                syn::Stmt::Item(_) => {}
            }
        }
        for (name, outer) in declared {
            if let Some(value) = outer {
                self.locals.insert(name, value);
            } else {
                self.locals.remove(&name);
            }
        }
        result
    }
    fn merge_locals(
        &mut self,
        mut left: FxHashMap<String, Origin>,
        mut right: FxHashMap<String, Origin>,
    ) {
        if left.is_empty() && right.is_empty() {
            self.locals.clear();
            return;
        }
        let mut merged =
            FxHashMap::with_capacity_and_hasher(left.len().max(right.len()), Default::default());
        for (name, left_val) in left.drain() {
            let right_val = right.remove(&name).unwrap_or_default();
            merged.insert(name, alternatives(left_val, right_val));
        }
        for (name, right_val) in right.drain() {
            merged.insert(name, alternatives(Origin::default(), right_val));
        }
        self.locals = merged;
    }
    fn discard_relative_wrapper_returns(&mut self, start: usize) {
        let nested = self.explicit_returns.split_off(start);
        self.explicit_returns.extend(
            nested
                .into_iter()
                .filter(|origin| !matches!(origin.place, Place::Relative | Place::RelativeResult)),
        );
    }
    fn expr(&mut self, expr: &syn::Expr) -> Origin {
        match expr {
            syn::Expr::Path(path) => path
                .path
                .get_ident()
                .and_then(|i| self.locals.get(&i.to_string()).cloned())
                .unwrap_or_default(),
            syn::Expr::Reference(e) => {
                let value = self.expr(&e.expr);
                if value.place == Place::RelativeResult {
                    // An exact borrowed receiver can select an extension trait
                    // before autoderef reaches Result's by-value adapters.
                    Origin::default()
                } else {
                    value
                }
            }
            syn::Expr::Paren(e) => self.expr(&e.expr),
            syn::Expr::Group(e) => self.expr(&e.expr),
            syn::Expr::Try(e) => {
                let mut value = self.expr(&e.expr);
                if value.place == Place::RelativeResult {
                    value.place = Place::Relative;
                }
                value
            }
            syn::Expr::Await(e) => self.expr(&e.base),
            syn::Expr::Async(e) => {
                let returns = self.explicit_returns.len();
                let value = self.block(&e.block);
                self.discard_relative_wrapper_returns(returns);
                if matches!(value.place, Place::Relative | Place::RelativeResult) {
                    Origin::default()
                } else {
                    value
                }
            }
            syn::Expr::TryBlock(e) => self.block(&e.block),
            syn::Expr::Cast(e) => self.expr(&e.expr),
            syn::Expr::Lit(e) => match &e.lit {
                syn::Lit::Str(value) => literal_origin(value.value()),
                syn::Lit::Int(value) => literal_origin(value.base10_digits().into()),
                _ => Origin::default(),
            },
            syn::Expr::Block(e) => self.block(&e.block),
            syn::Expr::Closure(e) => {
                let previous = self.locals.clone();
                let returns = self.explicit_returns.len();
                let value = self.expr(&e.body);
                self.discard_relative_wrapper_returns(returns);
                self.locals = previous;
                if matches!(value.place, Place::Relative | Place::RelativeResult) {
                    Origin::default()
                } else {
                    value
                }
            }
            syn::Expr::Unsafe(e) => self.block(&e.block),
            syn::Expr::Return(e) => {
                let value = e.expr.as_ref().map(|e| self.expr(e)).unwrap_or_default();
                self.explicit_returns.push(value.clone());
                value
            }
            syn::Expr::Call(call) => {
                let arguments: Vec<_> = call.args.iter().map(|e| self.expr(e)).collect();
                let syn::Expr::Path(path) = &*call.func else {
                    return Origin::default();
                };
                let name = path_name(&path.path);
                if let Some(local) = path
                    .path
                    .get_ident()
                    .and_then(|name| self.locals.get(&name.to_string()))
                    .cloned()
                {
                    return local;
                }
                if ["create_dir", "create_dir_all", "write", "create"].contains(&name.as_str()) {
                    if let (Some(expr), Some(value)) = (call.args.first(), arguments.first()) {
                        self.create(expr, value);
                    }
                }
                if name == "forget" && arguments.first().is_some_and(|v| v.place == Place::Owned) {
                    self.finding(expr, "scratch owner is forgotten instead of dropped");
                }
                let start = call.span().start();
                if self
                    .function
                    .relative_constructor_calls
                    .contains(&(start.line, start.column))
                {
                    // The independent identity index resolved the external
                    // API, including lexical shadow and explicit import checks.
                    return Origin::at(Place::RelativeResult);
                }
                // Resolve an actual local/qualified helper before recognizing
                // public factory APIs. A local tempdir/new name is not tempfile.
                if let Some(effects) = self.effect(&path.path) {
                    for (index, steps) in &effects.creates {
                        if let (Some(e), Some(v)) =
                            (call.args.iter().nth(*index), arguments.get(*index))
                        {
                            self.create(e, &parameter_origin(v.clone(), *steps));
                        }
                    }
                    let value = if matches!(effects.returns.place, Place::Unknown | Place::Unowned)
                        && !effects.returns.parameters.is_empty()
                    {
                        let mut returned = None;
                        for (index, steps) in &effects.returns.parameters {
                            let argument = arguments.get(*index).cloned().unwrap_or_default();
                            let mut value = if matches!(
                                argument.place,
                                Place::Relative | Place::RelativeResult
                            ) {
                                // A generic parameter summary describes path
                                // provenance, not the return value's Rust type.
                                // Unknown trait adapters cannot forward the
                                // checked value/Result identity through it.
                                unowned(argument)
                            } else {
                                parameter_origin(argument, *steps)
                            };
                            value.scratch |= effects.returns.scratch;
                            // An identity parameter can forward an owner; a path
                            // derived from it forwards placement and relative steps.
                            if effects.returns.value_kind != ValueKind::Unknown {
                                value.value_kind = effects.returns.value_kind;
                            }
                            returned = Some(match returned {
                                Some(previous) => alternatives(previous, value),
                                None => value,
                            });
                        }
                        returned.unwrap_or_default()
                    } else {
                        effects.returns
                    };
                    if self.static_initializer && value.place == Place::Owned {
                        self.finding(expr, "process-static scratch owner never runs Drop");
                    }
                    return value;
                }
                let expanded = self.expanded_path(&path.path);
                if self.function.id.crate_name == "neomacs_test_env"
                    && self
                        .function
                        .id
                        .file
                        .starts_with("crates/neomacs-test-env/src/")
                    && !self.function.id.file.contains("/src/bin/")
                    && !self.function.id.file.ends_with("/src/main.rs")
                    && expanded == ["crate", "RelativeTestPath", "new"]
                {
                    // The checked public export within the shared library.
                    // Package integration tests and binaries have their own
                    // crate roots and cannot use this identity shortcut.
                    return Origin::at(Place::RelativeResult);
                }
                let public_scratch = expanded.len() >= 2
                    && ["TestScratchDir", "DiagnosticScratchDir"]
                        .contains(&expanded[expanded.len() - 2].as_str())
                    && (expanded.len() == 2
                        || expanded
                            .first()
                            .is_some_and(|prefix| prefix == "neomacs_test_env"));
                let tempfile_factory = expanded.first().is_some_and(|prefix| prefix == "tempfile")
                    && (name == "tempdir"
                        || (name == "new" && expanded.iter().any(|part| part == "TempDir")));
                let bounded_factory = expanded
                    .first()
                    .is_some_and(|prefix| prefix == "neomacs_test_env")
                    && name == "bounded_temp_dir";
                if tempfile_factory
                    || bounded_factory
                    || (public_scratch && ["new", "new_in", "bounded"].contains(&name.as_str()))
                {
                    if self.static_initializer {
                        self.finding(expr, "process-static scratch owner never runs Drop");
                    }
                    return Origin::at(Place::Owned);
                }
                if expanded == ["tempfile", "Builder", "new"] {
                    return Origin::at(Place::TempBuilder);
                }
                if name == "temp_dir" {
                    return Origin::at(Place::Temporary { leaf: false });
                }
                if [
                    "workspace_root",
                    "repository_root",
                    "project_root",
                    "cargo_workspace_root",
                    "nextest_workspace_root",
                ]
                .contains(&name.as_str())
                {
                    return Origin::at(Place::Checkout);
                }
                if ["new", "from"].contains(&name.as_str())
                    && path
                        .path
                        .segments
                        .iter()
                        .any(|s| s.ident == "Path" || s.ident == "PathBuf")
                {
                    return constructed_path(
                        arguments
                            .first()
                            .cloned()
                            .unwrap_or_else(|| literal_origin(String::new())),
                    );
                }
                Origin::default()
            }
            syn::Expr::MethodCall(call) => {
                let mut receiver = self.expr(&call.receiver);
                let name = call.method.to_string();
                let static_scope = name == "get_or_init"
                    && matches!(&*call.receiver, syn::Expr::Path(p) if p.path.get_ident().is_some_and(|i| self.function.static_names.contains(&i.to_string()) && !self.locals.contains_key(&i.to_string())));
                let previous = self.static_initializer;
                self.static_initializer |= static_scope;
                let arguments: Vec<_> = call.args.iter().map(|e| self.expr(e)).collect();
                self.static_initializer = previous;
                if receiver.place == Place::RelativeResult {
                    // These are inherent Result operations that preserve its
                    // success value. Trait adapters and mutable path copies
                    // need new validation; a method name alone proves neither
                    // its trait identity nor its return contract.
                    return match name.as_str() {
                        "unwrap" | "expect" => {
                            receiver.place = Place::Relative;
                            receiver
                        }
                        "map_err" => receiver,
                        _ => Origin::default(),
                    };
                }
                if receiver.place == Place::Relative {
                    // After success extraction there are no inherent adapters
                    // on the immutable value. Same-named extension traits must
                    // not inherit Result's contract.
                    return Origin::default();
                }
                if ["tempdir", "tempdir_in"].contains(&name.as_str())
                    && receiver.place == Place::TempBuilder
                {
                    if self.static_initializer {
                        self.finding(expr, "process-static scratch owner never runs Drop");
                    }
                    return Origin::at(Place::Owned);
                }
                if ["keep", "into_path"].contains(&name.as_str()) && receiver.place == Place::Owned
                {
                    self.finding(
                        expr,
                        "scratch TempDir ownership escapes Drop through keep/into_path",
                    );
                    return Origin::at(Place::Temporary { leaf: true });
                }
                if name == "parent" {
                    return parent_origin(receiver);
                }
                if name == "pop" {
                    if let syn::Expr::Path(path) = &*call.receiver {
                        if let Some(name) = path.path.get_ident() {
                            self.locals
                                .insert(name.to_string(), parent_origin(receiver));
                        }
                    }
                    // PathBuf::pop returns bool, not the mutated path.
                    return Origin::default();
                }
                if name == "join" || name == "with_file_name" {
                    if let Some(argument) = arguments.first() {
                        return if name == "join" {
                            joined_origin(receiver, argument)
                        } else {
                            renamed_origin(receiver, argument)
                        };
                    }
                    return receiver;
                }
                if name == "push" || name == "set_file_name" {
                    // These PathBuf operations mutate a local path and return ().
                    if let (syn::Expr::Path(path), Some(argument)) =
                        (&*call.receiver, arguments.first())
                    {
                        if let Some(name) = path.path.get_ident() {
                            let value = if call.method == "push" {
                                joined_origin(receiver, argument)
                            } else {
                                renamed_origin(receiver, argument)
                            };
                            self.locals.insert(name.to_string(), value);
                        }
                    }
                    return Origin::default();
                }
                if ["create_dir", "create_dir_all", "write"].contains(&name.as_str()) {
                    self.create(&call.receiver, &receiver);
                }
                if name == "open" && receiver.place == Place::Owned {
                    return Origin::default();
                }
                // Only these known adapters preserve an owning value.
                // Other conversions can preserve placement, never a local lease.
                if !["unwrap", "expect", "clone", "to_owned", "map_err"].contains(&name.as_str()) {
                    receiver.value_kind = ValueKind::CopiedPath;
                }
                receiver
            }
            syn::Expr::Macro(e) if e.mac.path.is_ident("env") => {
                if syn::parse2::<syn::LitStr>(e.mac.tokens.clone())
                    .is_ok_and(|s| s.value() == "CARGO_MANIFEST_DIR")
                {
                    Origin::at(Place::Checkout)
                } else {
                    Origin::default()
                }
            }
            syn::Expr::Macro(e) if e.mac.path.is_ident("format") => {
                let parsed =
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                        .parse2(e.mac.tokens.clone());
                if let Ok(arguments) = parsed {
                    let values: Vec<_> = arguments.iter().map(|arg| self.expr(arg)).collect();
                    return formatted_origin(&values, &self.locals);
                }
                Origin::default()
            }
            syn::Expr::Macro(e) => {
                // Common assertion/log macros accept expression arguments. Strings
                // remain literals; never parse embedded fixture text as Rust.
                if !e.mac.tokens.is_empty() && !macro_tokens_only_literals(&e.mac.tokens) {
                    if let Ok(arguments) =
                        syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                            .parse2(e.mac.tokens.clone())
                    {
                        for arg in arguments {
                            self.expr(&arg);
                        }
                    }
                }
                Origin::default()
            }
            syn::Expr::Assign(e) => {
                let value = self.expr(&e.right);
                if let syn::Expr::Path(path) = &*e.left {
                    if let Some(name) = path.path.get_ident() {
                        self.locals.insert(name.to_string(), value);
                    }
                }
                Origin::default()
            }
            syn::Expr::If(e) => {
                self.expr(&e.cond);
                let incoming = self.locals.clone();
                let yes = self.block(&e.then_branch);
                let after_yes = self.locals.clone();
                self.locals = incoming;
                let no = e
                    .else_branch
                    .as_ref()
                    .map(|(_, e)| self.expr(e))
                    .unwrap_or_default();
                self.merge_locals(after_yes, self.locals.clone());
                alternatives(yes, no)
            }
            syn::Expr::ForLoop(e) => {
                self.expr(&e.expr);
                let incoming = self.locals.clone();
                self.block(&e.body);
                self.merge_locals(incoming, self.locals.clone());
                Origin::default()
            }
            syn::Expr::While(e) => {
                self.expr(&e.cond);
                let incoming = self.locals.clone();
                self.block(&e.body);
                self.merge_locals(incoming, self.locals.clone());
                Origin::default()
            }
            syn::Expr::Loop(e) => {
                let incoming = self.locals.clone();
                self.block(&e.body);
                self.merge_locals(incoming, self.locals.clone());
                Origin::default()
            }
            syn::Expr::Match(e) => {
                self.expr(&e.expr);
                let incoming = self.locals.clone();
                let mut result = Origin::default();
                let mut after = None;
                for arm in &e.arms {
                    self.locals = incoming.clone();
                    if let syn::Pat::Guard(pattern) = &arm.pat {
                        self.expr(&pattern.guard);
                    }
                    result = alternatives(result, self.expr(&arm.body));
                    if let Some(previous) = after.take() {
                        self.merge_locals(previous, self.locals.clone());
                    }
                    after = Some(self.locals.clone());
                }
                self.locals = after.unwrap_or(incoming);
                result
            }
            syn::Expr::Struct(e) => {
                for field in &e.fields {
                    self.expr(&field.expr);
                }
                Origin::default()
            }
            syn::Expr::Tuple(e) => {
                for value in &e.elems {
                    self.expr(value);
                }
                Origin::default()
            }
            syn::Expr::Array(e) => {
                for value in &e.elems {
                    self.expr(value);
                }
                Origin::default()
            }
            syn::Expr::Binary(e) => {
                self.expr(&e.left);
                self.expr(&e.right);
                Origin::default()
            }
            syn::Expr::Unary(e) => self.expr(&e.expr),
            // These do not create roots by themselves. Macro bodies are not expanded.
            _ => Origin::default(),
        }
    }
    fn run(mut self) -> (Effects, Vec<Finding>) {
        let mut returned = self.block(&self.function.block);
        if self.function.returns_owner {
            returned = Origin::at(Place::Owned);
        }
        if matches!(
            self.function.block.stmts.last(),
            Some(syn::Stmt::Expr(_, None))
        ) {
            self.explicit_returns.push(returned);
        }
        // A copied path cannot export a local lease, regardless of its
        // declared type or alias. Parameter-derived paths retain caller proof.
        for origin in &mut self.explicit_returns {
            if origin.place == Place::Owned
                && origin.parameters.is_empty()
                && origin.value_kind != ValueKind::DirectoryOwner
            {
                *origin = unowned(origin.clone());
            }
        }
        if let Some(first) = self.explicit_returns.first().cloned() {
            self.effects.returns = self
                .explicit_returns
                .into_iter()
                .skip(1)
                .fold(first, alternatives);
        }
        if self.function.async_function
            && matches!(
                self.effects.returns.place,
                Place::Relative | Place::RelativeResult
            )
        {
            self.effects.returns = Origin::default();
        }
        (self.effects, self.findings)
    }
}

fn merge_effects<'a>(effects: impl IntoIterator<Item = &'a Effects>) -> Effects {
    let mut effects = effects.into_iter();
    let Some(first) = effects.next() else {
        return Effects::default();
    };
    let mut merged = first.clone();
    for effect in effects {
        merge_creation_paths(&mut merged.creates, &effect.creates);
        merged.returns = alternatives(merged.returns, effect.returns.clone());
    }
    merged
}

fn analyze_with_effects(functions: &[Function<'_>]) -> (Vec<Effects>, Vec<Finding>) {
    let n = functions.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let index = CallIndex::new(functions);
    let mut effects = vec![Effects::default(); n];
    let mut findings_by_fn: Vec<Vec<Finding>> = vec![Vec::new(); n];
    let mut dependents: Vec<SmallVec<[usize; 4]>> = vec![SmallVec::new(); n];
    let mut deps_scratch: Vec<usize> = Vec::new();
    let mut changed: Vec<usize> = Vec::new();
    let mut updates: Vec<(usize, Effects, Vec<Finding>)> = Vec::new();

    // Pass 0: evaluate every function once against empty effects, recording
    // exact caller -> callee dependency edges for incremental worklist updates.
    for idx in 0..n {
        deps_scratch.clear();
        let (eff, fnds) = Analyzer::new(
            &functions[idx],
            functions,
            &index,
            &effects,
            Some(&mut deps_scratch),
        )
        .run();
        if !deps_scratch.is_empty() {
            deps_scratch.sort_unstable();
            deps_scratch.dedup();
            for &callee in &deps_scratch {
                dependents[callee].push(idx);
            }
        }
        if eff != effects[idx] || !fnds.is_empty() {
            updates.push((idx, eff, fnds));
        }
    }
    for (idx, eff, fnds) in updates.drain(..) {
        findings_by_fn[idx] = fnds;
        if eff != effects[idx] {
            effects[idx] = eff;
            changed.push(idx);
        }
    }

    let mut converged = changed.is_empty();
    let mut seen_stamp = vec![0u32; n];
    let mut stamp = 0u32;
    let mut worklist: Vec<usize> = Vec::new();

    // Source identities are file + lexical module/function/impl scope + line.
    // Incremental synchronous passes only re-evaluate callers of changed callees.
    if !converged {
        for _ in 1..32 {
            stamp += 1;
            worklist.clear();
            for &callee in &changed {
                for &caller in &dependents[callee] {
                    if seen_stamp[caller] != stamp {
                        seen_stamp[caller] = stamp;
                        worklist.push(caller);
                    }
                }
            }
            if worklist.is_empty() {
                converged = true;
                break;
            }
            for &idx in &worklist {
                let (eff, fnds) =
                    Analyzer::new(&functions[idx], functions, &index, &effects, None).run();
                updates.push((idx, eff, fnds));
            }
            changed.clear();
            for (idx, eff, fnds) in updates.drain(..) {
                findings_by_fn[idx] = fnds;
                if eff != effects[idx] {
                    effects[idx] = eff;
                    changed.push(idx);
                }
            }
            if changed.is_empty() {
                converged = true;
                break;
            }
        }
    }

    let mut findings = BTreeSet::new();
    for list in findings_by_fn {
        findings.extend(list);
    }
    if !converged {
        findings.insert(Finding {
            file: "<helper-resolution>".into(),
            line: 0,
            function: "<bounded fixed point>".into(),
            reason: "scratch creator summaries did not converge within 32 passes; review unresolved helper graph".into(),
        });
    }
    (effects, findings.into_iter().collect())
}

fn analyze(functions: &[Function<'_>]) -> Vec<Finding> {
    analyze_with_effects(functions).1
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Advance past ASCII whitespace and Rust line/block comments using SIMD `find`.
fn skip_ws_and_comments(source: &str, bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = match source[i + 2..].find('\n') {
                Some(off) => i + 2 + off + 1,
                None => len,
            };
        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    i
}

/// Advance past a Rust string literal (`"..."`) or character literal containing
/// a quote (`'"'`, `'\"'`). Returns `Some(next_idx)` if a literal was consumed.
fn skip_string_or_quote_char(bytes: &[u8], i: usize) -> Option<usize> {
    let len = bytes.len();
    if i >= len {
        return None;
    }
    if bytes[i] == b'\'' {
        if i + 2 < len && bytes[i + 1] == b'"' && bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
        if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
            return Some(i + 4);
        }
        return None;
    }
    if bytes[i] == b'"' {
        let mut j = i + 1;
        while j < len {
            let b = bytes[j];
            if b == b'\\' {
                j += 2;
            } else if b == b'"' {
                return Some(j + 1);
            } else {
                j += 1;
            }
        }
        return Some(len);
    }
    None
}

/// Check if an identifier ending at `end` is a raw-string prefix (`r`, `br`, `cr`)
/// followed by `###"..."###`, returning the index past the closing quotes/hashes.
/// Uses `str::find` (SIMD-accelerated) for common `r"..."`, `r#"..."#`, `r##"..."##`.
fn skip_raw_string_after_ident(
    source: &str,
    bytes: &[u8],
    ident: &str,
    end: usize,
) -> Option<usize> {
    if !matches!(ident, "r" | "br" | "cr") {
        return None;
    }
    let len = bytes.len();
    let mut j = end;
    let mut hashes = 0usize;
    while j < len && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= len || bytes[j] != b'"' {
        return None;
    }
    let body_start = j + 1;
    let needle: Option<&str> = match hashes {
        0 => Some("\""),
        1 => Some("\"#"),
        2 => Some("\"##"),
        3 => Some("\"###"),
        _ => None,
    };
    if let Some(closing) = needle {
        return Some(match source[body_start..].find(closing) {
            Some(off) => body_start + off + closing.len(),
            None => len,
        });
    }
    let mut pos = body_start;
    while let Some(off) = source[pos..].find('"') {
        let q = pos + off;
        let mut k = q + 1;
        let mut matched = 0usize;
        while matched < hashes && k < len && bytes[k] == b'#' {
            matched += 1;
            k += 1;
        }
        if matched == hashes {
            return Some(k);
        }
        pos = q + 1;
    }
    Some(len)
}

/// Single-pass zero-allocation token scan over a Rust source file (outside
/// comments and string literals):
/// 1. Records every `fn <ident>` definition name (as a borrowed `&str`) into `fn_names`.
/// 2. Returns `true` iff any direct scratch-guard sink identifier (`create_dir`,
///    `create_dir_all`, `write`, `create`, `forget`, `keep`, `into_path`,
///    `get_or_init`) is followed by whitespace/comments and `(` or `::<`.
fn scan_file_tokens<'a>(source: &'a str, fn_names: &mut FxHashSet<&'a str>) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut has_sink = false;
    let mut i = 0;
    while i < len {
        let after_ws = skip_ws_and_comments(source, bytes, i);
        if after_ws != i {
            i = after_ws;
            continue;
        }
        if let Some(next) = skip_string_or_quote_char(bytes, i) {
            i = next;
            continue;
        }
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &source[start..i];
            if let Some(after_raw) = skip_raw_string_after_ident(source, bytes, ident, i) {
                i = after_raw;
                continue;
            }
            if ident == "fn" {
                let mut j = skip_ws_and_comments(source, bytes, i);
                if j + 1 < len && bytes[j] == b'r' && bytes[j + 1] == b'#' {
                    j += 2;
                }
                if j < len && is_ident_start(bytes[j]) {
                    let name_start = j;
                    j += 1;
                    while j < len && is_ident_continue(bytes[j]) {
                        j += 1;
                    }
                    fn_names.insert(&source[name_start..j]);
                    i = j;
                }
            } else if !has_sink
                && matches!(
                    ident,
                    "create_dir"
                        | "create_dir_all"
                        | "write"
                        | "create"
                        | "forget"
                        | "keep"
                        | "into_path"
                        | "get_or_init"
                )
            {
                let next = skip_ws_and_comments(source, bytes, i);
                if next < len
                    && (bytes[next] == b'(' || (next + 2 < len && &bytes[next..next + 3] == b"::<"))
                {
                    has_sink = true;
                }
            }
        } else {
            i += 1;
        }
    }
    has_sink
}

/// Word-bounded identifier substring test (handles `r#<ident>` because `#` is
/// not an identifier character).
fn contains_ident(source: &str, needle: &str) -> bool {
    let bytes = source.as_bytes();
    for (idx, _) in source.match_indices(needle) {
        let before_ok = idx == 0 || !is_ident_continue(bytes[idx - 1]);
        let after = idx + needle.len();
        let after_ok = after == bytes.len() || !is_ident_continue(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// Lightweight AST pass used during downward closure to collect cross-file
/// call targets from a newly parsed `syn::File` without building `CleanupIndex`
/// or `ScopeFacts` twice.
fn collect_file_call_targets(
    file: &str,
    crate_name: &str,
    module: &[String],
    syntax: &syn::File,
    all_test_crates: &FxHashSet<String>,
    out: &mut Vec<(String, Vec<String>)>,
) {
    struct FileCallCollector<'a> {
        crate_name: &'a str,
        enabled: bool,
        module: Vec<String>,
        imports: Rc<FxHashMap<String, Vec<String>>>,
        all_test_crates: &'a FxHashSet<String>,
        out: &'a mut Vec<(String, Vec<String>)>,
    }
    impl FileCallCollector<'_> {
        fn record_path(&mut self, path: &syn::Path) {
            let original = path_segments(path);
            let Some(first_orig) = original.first() else {
                return;
            };
            let from_import = self.imports.contains_key(first_orig);
            let mut target = if let Some(import) = self.imports.get(first_orig) {
                let mut expanded = import.clone();
                expanded.extend(original.into_iter().skip(1));
                expanded
            } else {
                original
            };
            let Some(first) = target.first().cloned() else {
                return;
            };
            if first == "Self" {
                return;
            }
            let mut module = self.module.clone();
            if first == "crate" {
                module.clear();
                target.remove(0);
                module.extend(target);
                self.out.push((self.crate_name.to_owned(), module));
            } else if first == "self" {
                target.remove(0);
                module.extend(target);
                self.out.push((self.crate_name.to_owned(), module));
            } else if first == "super" {
                while target.first().is_some_and(|part| part == "super") {
                    module.pop();
                    target.remove(0);
                }
                module.extend(target);
                self.out.push((self.crate_name.to_owned(), module));
            } else {
                if self.all_test_crates.contains(first.as_str()) && target.len() >= 2 {
                    self.out.push((first.clone(), target[1..].to_vec()));
                }
                if from_import {
                    self.out.push((self.crate_name.to_owned(), target));
                } else {
                    module.extend(target);
                    self.out.push((self.crate_name.to_owned(), module));
                }
            }
        }
    }
    impl<'ast> Visit<'ast> for FileCallCollector<'_> {
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            let enabled = self.enabled;
            self.enabled |= test_attributes(&item.attrs);
            let imports = Rc::clone(&self.imports);
            self.imports = if let Some((_, items)) = &item.content {
                item_imports(items)
            } else {
                Rc::new(FxHashMap::default())
            };
            self.module.push(item.ident.to_string());
            visit::visit_item_mod(self, item);
            self.module.pop();
            self.imports = imports;
            self.enabled = enabled;
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            let enabled = self.enabled;
            self.enabled |= test_attributes(&item.attrs);
            visit::visit_item_impl(self, item);
            self.enabled = enabled;
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            let enabled = self.enabled;
            self.enabled |= test_attributes(&item.attrs);
            let imports = Rc::clone(&self.imports);
            self.imports = block_imports(&item.block, &self.imports);
            visit::visit_item_fn(self, item);
            self.imports = imports;
            self.enabled = enabled;
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            let enabled = self.enabled;
            self.enabled |= test_attributes(&item.attrs);
            let imports = Rc::clone(&self.imports);
            self.imports = block_imports(&item.block, &self.imports);
            visit::visit_impl_item_fn(self, item);
            self.imports = imports;
            self.enabled = enabled;
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if self.enabled
                && let syn::Expr::Path(path) = &*call.func
            {
                self.record_path(&path.path);
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_macro(&mut self, mac: &'ast syn::ExprMacro) {
            if self.enabled
                && !mac.mac.tokens.is_empty()
                && !macro_tokens_only_literals(&mac.mac.tokens)
            {
                if let Ok(arguments) =
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                        .parse2(mac.mac.tokens.clone())
                {
                    for arg in &arguments {
                        self.visit_expr(arg);
                    }
                }
            }
        }
        fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
            if self.enabled
                && !stmt.mac.tokens.is_empty()
                && !macro_tokens_only_literals(&stmt.mac.tokens)
            {
                if let Ok(arguments) =
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                        .parse2(stmt.mac.tokens.clone())
                {
                    for arg in &arguments {
                        self.visit_expr(arg);
                    }
                }
            }
        }
    }
    let mut visitor = FileCallCollector {
        crate_name,
        enabled: crate_name.ends_with("_tests")
            || crate_name.ends_with("_test_support")
            || test_path(file)
            || test_attributes(&syntax.attrs),
        module: module.to_vec(),
        imports: item_imports(&syntax.items),
        all_test_crates,
        out,
    };
    visitor.visit_file(syntax);
}

fn source_files(directory: &Path, output: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !["target", "tmp", ".git", "vendor", "node_modules"]
                .iter()
                .any(|name| entry.file_name().to_string_lossy() == *name)
            {
                source_files(&path, output)?;
            }
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            output.push(path);
        }
    }
    Ok(())
}

pub(super) fn scan_workspace(root: &Path) -> Result<ScanReport, String> {
    scan_workspace_with_seeded_sources(root, &[])
}

pub(super) fn scan_workspace_with_seeded_sources(
    root: &Path,
    seeded: &[(&str, &str)],
) -> Result<ScanReport, String> {
    let mut files = Vec::new();
    for child in ["crates", "tools", "tests"] {
        let path = root.join(child);
        if path.is_dir() {
            source_files(&path, &mut files).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    files.sort();
    let mut sources = Vec::with_capacity(files.len() + seeded.len());
    for path in files {
        let relative = path
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(&path).map_err(|e| format!("{relative}: {e}"))?;
        sources.push((relative, source));
    }
    for &(relative, source) in seeded {
        sources.push((relative.to_owned(), source.to_owned()));
    }
    scan_sources(sources)
}

fn scan_sources(sources: Vec<(String, String)>) -> Result<ScanReport, String> {
    // An explicit crate-root extern alias affects paths in sibling module
    // files too. Gather these negative identity facts before filtering the
    // functions under test. Conservatively include aliases in other scopes.
    let mut extern_shadowed_crates = FxHashSet::default();
    for (file, source) in &sources {
        if source.contains("extern") && source.contains("neomacs_test_env") {
            let syntax = syn::parse_file(source).map_err(|error| format!("{file}: {error}"))?;
            if relative_extern_shadow(&syntax) {
                extern_shadowed_crates.insert(source_crate_name(file));
            }
        }
    }

    struct CandidateFile {
        relative: String,
        source: String,
        crate_name: String,
        module: Vec<String>,
        extern_shadow: bool,
    }

    let mut candidates = Vec::new();
    let mut all_test_crates = FxHashSet::default();
    for (relative, source) in sources {
        if relative == OWNER_MODULE {
            continue;
        }
        if !(test_path(&relative)
            || relative
                .split('/')
                .nth(1)
                .is_some_and(|name| name.ends_with("-tests") || name.ends_with("-test-support"))
            || source.contains("#[test]")
            || source.contains("cfg(test)")
            || source.contains("test-support"))
        {
            continue;
        }
        let crate_name = source_crate_name(&relative);
        let module = file_module(&relative);
        let extern_shadow = extern_shadowed_crates.contains(&crate_name);
        all_test_crates.insert(crate_name.clone());
        candidates.push(CandidateFile {
            relative,
            source,
            crate_name,
            module,
            extern_shadow,
        });
    }

    let total_files = candidates.len();
    if total_files == 0 {
        return Ok(ScanReport::default());
    }

    // Build a fast borrowed byte-level `fn <name>` definition index for sound
    // downward closure, group files by crate for fast upward closure, and seed
    // every file containing a direct sink call identifier — in one linear pass.
    let mut fn_defs: FxHashMap<&str, FxHashMap<&str, SmallVec<[usize; 2]>>> = FxHashMap::default();
    let mut files_by_crate: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    let mut fn_name_scratch: FxHashSet<&str> = FxHashSet::default();
    let mut parsed_mask = vec![false; total_files];
    let mut queue: Vec<usize> = Vec::new();
    for (idx, cand) in candidates.iter().enumerate() {
        let crate_str = cand.crate_name.as_str();
        files_by_crate.entry(crate_str).or_default().push(idx);
        fn_name_scratch.clear();
        let has_sink = scan_file_tokens(&cand.source, &mut fn_name_scratch);
        let crate_defs = fn_defs.entry(crate_str).or_default();
        for name in fn_name_scratch.drain() {
            crate_defs.entry(name).or_default().push(idx);
        }
        if has_sink {
            parsed_mask[idx] = true;
            queue.push(idx);
        }
    }

    // Parsed ASTs retained across demand-driven closure rounds so `Function`
    // borrows `&syn::Block` directly with zero AST cloning.
    let mut parsed_files: Vec<(usize, syn::File)> = Vec::new();
    let mut expanded_creators: FxHashSet<(String, Vec<String>)> = FxHashSet::default();
    let mut cross_crate_mentions: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    let mut call_targets_scratch: Vec<(String, Vec<String>)> = Vec::new();

    loop {
        // 1. Downward closure: parse queued files and pull in any unparsed
        //    file defining a candidate callee for any cross-file call.
        let mut cursor = 0;
        while cursor < queue.len() {
            let cand_idx = queue[cursor];
            cursor += 1;
            let cand = &candidates[cand_idx];
            let syntax = syn::parse_file(&cand.source)
                .map_err(|error| format!("{}: {error}", cand.relative))?;
            call_targets_scratch.clear();
            collect_file_call_targets(
                &cand.relative,
                &cand.crate_name,
                &cand.module,
                &syntax,
                &all_test_crates,
                &mut call_targets_scratch,
            );
            for (target_crate, target_path) in call_targets_scratch.drain(..) {
                let Some(callee_name) = target_path.last() else {
                    continue;
                };
                if let Some(def_files) = fn_defs
                    .get(target_crate.as_str())
                    .and_then(|defs| defs.get(callee_name.as_str()))
                {
                    for &def_idx in def_files {
                        let def_cand = &candidates[def_idx];
                        if !parsed_mask[def_idx]
                            && target_path.starts_with(&def_cand.module)
                            && target_path[def_cand.module.len()..target_path.len() - 1]
                                .iter()
                                .all(|seg| {
                                    seg.split("::")
                                        .all(|part| contains_ident(&def_cand.source, part))
                                })
                        {
                            parsed_mask[def_idx] = true;
                            queue.push(def_idx);
                        }
                    }
                }
            }
            parsed_files.push((cand_idx, syntax));
        }
        queue.clear();

        // 2. Analyze all currently parsed files.
        let mut functions = Vec::new();
        for (cand_idx, syntax) in &parsed_files {
            let cand = &candidates[*cand_idx];
            functions.extend(collect_parsed_file(
                &cand.relative,
                &cand.source,
                syntax,
                cand.extern_shadow,
            ));
        }
        let (effects, findings) = analyze_with_effects(&functions);

        // 3. Upward closure: any helper with non-empty `creates` can turn an
        //    unparsed caller into a finding site even without a direct sink.
        //    Only files in the helper's crate (or mentioning that crate) that
        //    can legally name the helper's owner/parent module + ident can call it.
        for (func, eff) in functions.iter().zip(effects.iter()) {
            if eff.creates.is_empty() || !func.id.module_item() {
                continue;
            }
            let item_path = func.id.item_path();
            if !expanded_creators.insert((func.id.crate_name.clone(), item_path)) {
                continue;
            }
            let owner_ident = func
                .id
                .owner
                .as_deref()
                .map(|o| o.rsplit("::").next().unwrap_or(o));
            let parent_mod = if owner_ident.is_none() {
                func.id.module.last().map(String::as_str)
            } else {
                None
            };
            let target_crate = func.id.crate_name.as_str();
            let same_crate = files_by_crate
                .get(target_crate)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let other_crate = cross_crate_mentions
                .entry(func.id.crate_name.clone())
                .or_insert_with(|| {
                    candidates
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| {
                            c.crate_name != target_crate && contains_ident(&c.source, target_crate)
                        })
                        .map(|(i, _)| i)
                        .collect()
                });
            for &cand_idx in same_crate.iter().chain(other_crate.iter()) {
                if parsed_mask[cand_idx] {
                    continue;
                }
                let cand = &candidates[cand_idx];
                let qualifier_ok = if let Some(owner) = owner_ident {
                    contains_ident(&cand.source, owner)
                } else if let Some(parent) = parent_mod {
                    cand.module.starts_with(&func.id.module) || contains_ident(&cand.source, parent)
                } else {
                    true
                };
                if qualifier_ok && contains_ident(&cand.source, &func.id.name) {
                    parsed_mask[cand_idx] = true;
                    queue.push(cand_idx);
                }
            }
        }

        if queue.is_empty() {
            return Ok(ScanReport {
                files: total_files,
                functions: functions.len(),
                findings,
            });
        }
    }
}

fn fixture(source: &str) -> Vec<Finding> {
    let syntax = syn::parse_file(source).unwrap();
    let functions = collect_parsed_file("crates/fixture-tests/src/lib.rs", source, &syntax, false);
    analyze(&functions)
}

#[test]
fn scratch_guard_rejects_actual_xtask_factory_shape() {
    let hits = fixture(
        r#"fn tempdir() -> PathBuf {
        let dir = repository_root().join("tmp").join(format!("xtask-tests-{}-{}", std::process::id(), SystemTime::now().as_nanos()));
        fs::create_dir_all(&dir).unwrap(); dir
    }"#,
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
}

#[test]
fn scratch_guard_rejects_gui_creator_helpers_and_parent_lifetime_escape() {
    let hits = fixture(
        r#"fn fresh_artifact_dir(path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref(); fs::create_dir_all(path).unwrap(); path.to_path_buf()
    }
    fn gui() { let root = workspace_root(); let path = root.join(format!("tmp/issue-{}", std::process::id())); fresh_artifact_dir(&path); }"#,
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
}

#[test]
fn scratch_guard_accepts_owned_children_and_read_only_prefixes() {
    let hits = fixture(
        r#"fn test() {
        let root = TestScratchDir::new("positive").unwrap();
        fs::create_dir_all(root.path().join("tmp/child")).unwrap();
        fs::write(root.path().join("result"), b"ok").unwrap();
        let prefix = workspace_root().join("tmp/read-only");
        fs::read_to_string(prefix.join("old.log")).unwrap();
        let diagnostic = DiagnosticScratchDir::new("manual").unwrap();
        fs::write(diagnostic.path().join("receipt"), b"ok").unwrap();
    }"#,
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn scratch_guard_accepts_scoped_tempfiles_but_rejects_keep() {
    assert!(fixture(r#"fn test() { let dir = tempfile::tempdir().unwrap(); fs::create_dir_all(dir.path().join("child")).unwrap(); }"#).is_empty());
    let hits = fixture(
        r#"fn test() { let dir = tempfile::tempdir().unwrap().keep(); fs::write(dir.join("log"), b"x").unwrap(); }"#,
    );
    assert!(
        hits.iter().any(|hit| hit.reason.contains("escapes Drop")),
        "{hits:?}"
    );
}

#[test]
fn scratch_guard_ignores_embedded_rust_and_plain_path_literals() {
    assert!(fixture(r##"fn test() {
        let rust = r#"fn bad() { let p = workspace_root().join(\"tmp/raw\"); fs::create_dir_all(p); }"#;
        let path = Path::new("/tmp/read-only"); assert!(path.is_absolute());
    }"##).is_empty());
}

#[test]
fn scratch_guard_rejects_process_static_tempdir_owners() {
    let hits = fixture(
        r#"static HOME: OnceLock<Canonical> = OnceLock::new();
    fn home() -> &'static Canonical { HOME.get_or_init(|| {
        let root = tempfile::tempdir().unwrap(); Canonical { root }
    }) }"#,
    );
    assert!(
        hits.iter()
            .any(|hit| hit.reason.contains("never runs Drop")),
        "{hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_source_proved_scoped_directory_owner() {
    let hits = fixture(
        r#"
        use std::fs;
struct Scoped(PathBuf);
    impl Scoped { fn new() -> Self { let root = std::env::temp_dir().join("owned"); fs::create_dir_all(&root).unwrap(); Self(root) } }
    impl Drop for Scoped { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn test() { let root = Scoped::new(); fs::write(root.path().join("file"), b"x"); }"#,
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn scratch_guard_tracks_creator_parameter_positions_with_wildcards() {
    let hits = fixture(
        r#"fn create(_: bool, path: &Path) { fs::create_dir_all(path).unwrap(); }
    fn test() { let path = workspace_root().join("tmp/wildcard"); create(true, &path); }"#,
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
}

#[test]
fn scratch_guard_follows_expression_arguments_without_expanding_fixture_strings() {
    let hits = fixture(
        r#"fn test() {
        let path = workspace_root().join("tmp/assertion-leaf");
        assert!(fs::create_dir_all(path).is_ok(), "a fixture string is not code");
    }"#,
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
}

#[test]
fn scratch_guard_keeps_distinct_module_return_ownership() {
    let hits = fixture(
        r#"
        mod raw { pub fn scratch() -> PathBuf { workspace_root().join("tmp/raw") } }
        mod owned { pub fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() } }
        fn check() { let path = raw::scratch(); fs::create_dir_all(path).unwrap(); }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "a later Owned helper must not erase raw::scratch: {hits:?}"
    );
}

#[test]
fn scratch_guard_keeps_distinct_files_return_ownership() {
    let hits = scan_sources(vec![
        (
            "crates/fixture-tests/src/raw.rs".into(),
            r#"
        fn scratch() -> PathBuf { workspace_root().join("tmp/raw") }
        fn check() { fs::create_dir_all(scratch()).unwrap(); }
    "#
            .into(),
        ),
        (
            "crates/fixture-tests/src/owned.rs".into(),
            r#"
        fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() }
    "#
            .into(),
        ),
    ])
    .unwrap()
    .findings;
    assert_eq!(
        hits.len(),
        1,
        "a different file's helper must not erase raw provenance: {hits:?}"
    );
}

#[test]
fn scratch_guard_does_not_merge_unrelated_impl_new_effects() {
    let hits = fixture(
        r#"
        struct Writer; impl Writer { fn new(path: &Path) -> Self { fs::create_dir_all(path).unwrap(); Self } }
        struct View; impl View { fn new(path: &Path) -> Self { Self } }
        fn check() { let path = workspace_root().join("tmp/read-only"); let _ = View::new(&path); }
    "#,
    );
    assert!(
        hits.is_empty(),
        "Writer::new's creator effect is not View::new's: {hits:?}"
    );
}

#[test]
fn scratch_guard_scopes_nested_impl_drop_ownership() {
    let hits = fixture(
        r#"
        use std::fs;
        struct Safe { root: PathBuf }
        impl Drop for Safe { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }
        impl Safe { fn helper() {
            struct Leaky { root: PathBuf }
            impl Leaky { fn new() -> Self { let root = workspace_root().join("tmp/leaky"); fs::create_dir_all(&root).unwrap(); Self { root } } }
            let _ = Leaky::new();
        } }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "Leaky cannot inherit enclosing Safe's Drop fields: {hits:?}"
    );
}

#[test]
fn scratch_guard_separates_same_root_fields_of_top_level_types() {
    let hits = fixture(
        r#"
        use std::fs;
        struct Safe { root: PathBuf }
        impl Safe { fn new() -> Self { let root = workspace_root().join("tmp/safe"); fs::create_dir_all(&root).unwrap(); Self { root } } }
        impl Drop for Safe { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }
        struct Leaky { root: PathBuf }
        impl Leaky { fn new() -> Self { let root = workspace_root().join("tmp/leaky"); fs::create_dir_all(&root).unwrap(); Self { root } } }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "only Safe's own constructor has its directory Drop: {hits:?}"
    );
}

#[test]
fn scratch_guard_scopes_same_named_types_in_separate_modules() {
    let hits = fixture(
        r#"
        mod safe {
            use std::fs;
            struct Holder { root: PathBuf }
            impl Holder { fn new() -> Self { let root = workspace_root().join("tmp/safe"); fs::create_dir_all(&root).unwrap(); Self { root } } }
            impl Drop for Holder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }
        }
        mod raw {
            struct Holder { root: PathBuf }
            impl Holder { fn new() -> Self { let root = workspace_root().join("tmp/raw"); fs::create_dir_all(&root).unwrap(); Self { root } } }
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "same type spelling in another module does not import Drop: {hits:?}"
    );
}

#[test]
fn scratch_guard_resolves_explicit_helper_import_aliases() {
    let hits = fixture(
        r#"
        mod raw { pub fn scratch() -> PathBuf { workspace_root().join("tmp/raw") } }
        mod owned { pub fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() } }
        use crate::raw::scratch as selected;
        fn check() { fs::write(selected(), b"x").unwrap(); }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "explicit imported helper aliases preserve their target: {hits:?}"
    );
}

#[test]
fn scratch_guard_merges_cfg_ambiguous_returns_without_claiming_owned() {
    let hits = fixture(
        r#"
        #[cfg(feature = "raw")] fn scratch() -> PathBuf { workspace_root().join("tmp/raw") }
        #[cfg(not(feature = "raw"))] fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() }
        fn check() { fs::create_dir_all(scratch()).unwrap(); }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "ambiguous Raw/Owned is never last-return Owned: {hits:?}"
    );
}

#[test]
fn scratch_guard_does_not_treat_unused_cleanup_closure_as_drop() {
    let hits = fixture(
        r#"
        use std::fs;
        struct Leaky { root: PathBuf }
        impl Drop for Leaky { fn drop(&mut self) { let unused = || fs::remove_dir_all(&self.root); } }
        impl Leaky { fn new() -> Self { let root = workspace_root().join("tmp/leaky"); fs::create_dir_all(&root).unwrap(); Self { root } } }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "a mentioned cleanup that is never called is not ownership proof: {hits:?}"
    );
}

#[test]
fn scratch_guard_keeps_cfg_trait_candidate_when_inherent_is_conditional() {
    let hits = fixture(
        r#"
        trait Build { fn scratch() -> PathBuf; }
        struct Root;
        #[cfg(feature = "raw")]
        impl Build for Root { fn scratch() -> PathBuf { workspace_root().join("tmp/raw") } }
        #[cfg(not(feature = "raw"))]
        impl Root { fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() } }
        fn check() { fs::create_dir_all(Root::scratch()).unwrap(); }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "inactive inherent ownership must not hide raw trait result: {hits:?}"
    );
}

#[test]
fn scratch_guard_prefers_proved_unconditional_inherent_over_trait() {
    let hits = fixture(
        r#"
        trait Build { fn scratch() -> PathBuf; }
        struct Root;
        impl Build for Root { fn scratch() -> PathBuf { workspace_root().join("tmp/raw") } }
        impl Root { fn scratch() -> TestScratchDir { TestScratchDir::new("owned").unwrap() } }
        fn check() { fs::create_dir_all(Root::scratch().path().join("child")).unwrap(); }
    "#,
    );
    assert!(
        hits.is_empty(),
        "an unconditional inherent method is the actual selected method: {hits:?}"
    );
}

#[test]
fn scratch_guard_local_closure_shadows_owned_module_helper() {
    let hits = fixture(
        r#"
        fn scratch() -> TestScratchDir { TestScratchDir::new("unrelated").unwrap() }
        fn check() {
            let scratch = || workspace_root().join("tmp/raw");
            fs::create_dir_all(scratch()).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "the local closure does not call the module's Owned helper: {hits:?}"
    );
}

#[test]
fn scratch_guard_callback_parameter_shadows_owned_module_helper() {
    let hits = fixture(
        r#"
        fn scratch() -> TestScratchDir { TestScratchDir::new("unrelated").unwrap() }
        fn run(scratch: impl Fn() -> PathBuf) { fs::create_dir_all(scratch()).unwrap(); }
        fn check() { run(|| workspace_root().join("tmp/raw")); }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "the callback parameter cannot borrow module-helper ownership: {hits:?}"
    );
}

#[test]
fn scratch_guard_unused_closure_cannot_promote_outer_raw_path() {
    let hits = fixture(
        r#"
        fn check() {
            let owner = TestScratchDir::new("live").unwrap();
            let mut path = workspace_root().join("tmp/raw");
            let unused = || path = owner.path().join("unused");
            fs::create_dir_all(path).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "an uncalled closure does not execute its assignment: {hits:?}"
    );
}

#[test]
fn scratch_guard_inner_block_reassignment_keeps_outer_raw_provenance() {
    let hits = fixture(
        r#"
        fn check() {
            let owner = TestScratchDir::new("live").unwrap();
            let mut path = owner.path().join("child");
            { path = workspace_root().join("tmp/raw"); }
            fs::create_dir_all(path).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "outer assignment survives the inner block: {hits:?}"
    );
}

#[test]
fn scratch_guard_shadow_restores_outer_origin_at_first_declaration() {
    let hits = fixture(
        r#"
        fn check() {
            let owner = TestScratchDir::new("live").unwrap();
            let mut path = owner.path().join("safe");
            {
                path = std::env::temp_dir().join("raw");
                let path = owner.path().join("shadow");
            }
            fs::create_dir_all(path).unwrap();
            let mut initialized = owner.path().join("safe-initializer");
            {
                let initialized = {
                    initialized = std::env::temp_dir().join("raw-initializer");
                    owner.path().join("shadow-initializer")
                };
            }
            fs::create_dir_all(initialized).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        2,
        "restore outer assignments made before the declaration and by its initializer: {hits:?}"
    );
}

#[test]
fn scratch_guard_exhaustive_match_merges_only_completed_arms() {
    let hits = fixture(
        r#"
        fn check(flag: bool) {
            let owner = TestScratchDir::new("live").unwrap();
            let mut path = std::env::temp_dir().join("unused");
            match flag {
                true => { path = owner.path().join("first"); }
                false => { path = owner.path().join("second"); }
            }
            fs::create_dir_all(path).unwrap();
        }
    "#,
    );
    assert!(
        hits.is_empty(),
        "every exhaustive match arm assigns an owned child before creation: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_owned_path_join_escapes() {
    let hits = fixture(
        r#"
        fn check(unknown: &str, number: u32) {
            let root = TestScratchDir::new("live").unwrap();
            fs::create_dir_all(root.path().join("/tmp/issue-123")).unwrap();
            fs::create_dir_all(root.path().join("../issue-123")).unwrap();
            fs::create_dir_all(root.path().join("child").join("../../issue-123")).unwrap();
            fs::create_dir_all(root.path().join(unknown)).unwrap();
            let absolute = "/tmp/issue-123";
            fs::create_dir_all(root.path().join(absolute)).unwrap();
            fs::create_dir_all(root.path().join(format!("/tmp/issue-{}", number))).unwrap();
            fs::create_dir_all(root.path().join(format!("child-{}", unknown))).unwrap();
            fs::create_dir_all(format!("{}/../issue-123", root.path().display())).unwrap();
            fs::create_dir_all(format!("/tmp/issue-{}", number)).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        9,
        "absolute, escaping, or unproved operands lose ownership: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_owned_path_push_escapes() {
    let hits = fixture(
        r#"
        fn check(unknown: &str) {
            let root = TestScratchDir::new("live").unwrap();
            let mut absolute = root.path().to_path_buf();
            absolute.push("/tmp/issue-123");
            fs::create_dir_all(absolute).unwrap();
            let mut parent = root.path().to_path_buf();
            parent.push("../issue-123");
            fs::create_dir_all(parent).unwrap();
            let mut nested = root.path().join("child");
            nested.push("../../issue-123");
            fs::create_dir_all(nested).unwrap();
            let mut unproved = root.path().to_path_buf();
            unproved.push(unknown);
            fs::create_dir_all(unproved).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        4,
        "PathBuf::push updates local path provenance: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_lexical_navigation_within_owned_root() {
    let hits = fixture(
        r#"
        fn check(flag: bool) {
            let root = TestScratchDir::new("live").unwrap();
            let child = if flag {
                root.path().join("child/grandchild")
            } else {
                root.path().join("sibling")
            };
            fs::create_dir_all(child.join("../inside")).unwrap();
            let mut nested = root.path().join("child/grandchild");
            nested.push("../inside");
            fs::create_dir_all(nested).unwrap();
            fs::create_dir_all(root.path().join("child/../inside")).unwrap();
            let relative = "child/inside";
            fs::create_dir_all(root.path().join(relative)).unwrap();
            fs::create_dir_all(root.path().join(Path::new("child"))).unwrap();
        }
    "#,
    );
    assert!(
        hits.is_empty(),
        "proved relative navigation remains owned: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_unowned_path_constructor_operands() {
    let hits = fixture(
        r#"
        fn check(unknown: &str, number: u32) {
            let root = TestScratchDir::new("live").unwrap();
            fs::create_dir_all(PathBuf::from("/tmp/issue-123")).unwrap();
            fs::create_dir_all(Path::new("/tmp/issue-123")).unwrap();
            fs::create_dir_all(root.path().join(PathBuf::from(unknown))).unwrap();
            fs::create_dir_all(root.path().join(Path::new(unknown))).unwrap();
            fs::create_dir_all(PathBuf::from(format!("/tmp/issue-{}", number))).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        5,
        "absolute and unproved constructor operands are unowned: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_owned_filename_replacement_escapes() {
    let hits = fixture(
        r#"
        fn check(unknown: &str) {
            let root = TestScratchDir::new("live").unwrap();
            fs::create_dir_all(root.path().with_file_name("sibling")).unwrap();
            fs::create_dir_all(root.path().join("child").with_file_name("/tmp/issue-123")).unwrap();
            fs::create_dir_all(root.path().join("child").with_file_name("../issue-123")).unwrap();
            fs::create_dir_all(root.path().join("child").with_file_name(unknown)).unwrap();
            let mut sibling = root.path().to_path_buf();
            sibling.set_file_name("sibling");
            fs::create_dir_all(sibling).unwrap();
            let mut absolute = root.path().join("child");
            absolute.set_file_name("/tmp/issue-123");
            fs::create_dir_all(absolute).unwrap();
            let mut parent = root.path().join("child");
            parent.set_file_name("../issue-123");
            fs::create_dir_all(parent).unwrap();
            let mut unproved = root.path().join("child");
            unproved.set_file_name(unknown);
            fs::create_dir_all(unproved).unwrap();
        }
    "#,
    );
    assert_eq!(
        hits.len(),
        8,
        "filename replacement must remain beneath the owner: {hits:?}"
    );
}

#[test]
fn scratch_guard_preserves_proved_owned_copies_and_relative_filenames() {
    let hits = fixture(
        r#"
        fn check() {
            let root = TestScratchDir::new("live").unwrap();
            fs::create_dir_all(PathBuf::from(root.path()).join("child")).unwrap();
            fs::create_dir_all(Path::new(root.path()).join("child")).unwrap();
            fs::create_dir_all(PathBuf::from(format!("{}", root.path().display())).join("child")).unwrap();
            fs::create_dir_all(PathBuf::from(format!("{}/child", root.path().display()))).unwrap();
            let relative = "child";
            fs::create_dir_all(root.path().join(format!("{relative}/result-{}", 42))).unwrap();
            fs::create_dir_all(root.path().join("child").with_file_name("sibling")).unwrap();
            let mut filename = root.path().join("child");
            filename.set_file_name("sibling");
            fs::create_dir_all(filename).unwrap();
        }
    "#,
    );
    assert!(
        hits.is_empty(),
        "proved copies and relative child filenames remain owned: {hits:?}"
    );
}

#[test]
fn scratch_guard_keeps_generic_user_and_build_output_helpers_outside_scratch_policy() {
    let hits = fixture(
        r#"
        fn user_output(path: &Path) {
            fs::write(PathBuf::from(path), b"user output").unwrap();
        }
        fn build_output(base: &Path) {
            fs::write(base.join("generated.rs"), b"build output").unwrap();
            fs::write(PathBuf::from(format!("{}/generated.rs", base.display())), b"build output").unwrap();
        }
        fn explicit_output() {
            fs::write(Path::new("/user-selected/output"), b"user output").unwrap();
        }
    "#,
    );
    assert!(
        hits.is_empty(),
        "generic non-scratch I/O is not prohibited: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_custom_drop_that_can_return_before_cleanup() {
    let hits = fixture(
        r#"
        use std::fs;
        struct Sometimes { root: PathBuf, keep: bool }
        impl Sometimes {
            fn new() -> Self {
                let root = std::env::temp_dir().join("conditional-cleanup");
                fs::create_dir_all(&root).unwrap();
                Self { root, keep: true }
            }
        }
        impl Drop for Sometimes {
            fn drop(&mut self) {
                if self.keep { return; }
                let _ = fs::remove_dir_all(&self.root);
            }
        }
        fn check() { let scope = Sometimes::new(); }
        "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "conditional early return does not prove custom Drop cleanup: {hits:?}"
    );
}

#[test]
fn scratch_guard_keeps_returned_owner_binding_distinct_from_inner_shadow() {
    let hits = fixture(
        r#"
        use std::fs;
        struct Scoped { root: PathBuf }
        impl Scoped {
            fn new() -> Self {
                let root = std::env::temp_dir().join("owned-outer");
                fs::create_dir_all(&root).unwrap();
                {
                    let root = std::env::temp_dir().join("unowned-inner");
                    fs::create_dir_all(&root).unwrap();
                }
                Self { root }
            }
        }
        impl Drop for Scoped {
            fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); }
        }
        fn check() { let scope = Scoped::new(); }
        "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "only the returned outer binding enters the source-proved owner: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_path_copy_that_outlives_its_local_owner() {
    let hits = fixture(
        r#"
        fn escaped() -> PathBuf {
            let owner = TestScratchDir::new("dead-owner").unwrap();
            owner.path().to_path_buf()
        }
        type P = PathBuf;
        fn escaped_alias() -> P {
            let owner = TestScratchDir::new("dead-alias-owner").unwrap();
            owner.path().to_path_buf()
        }
        fn escaped_string() -> String {
            let owner = TestScratchDir::new("dead-string-owner").unwrap();
            owner.path().to_string_lossy().into_owned()
        }
        fn escaped_opaque() -> impl AsRef<Path> {
            let owner = TestScratchDir::new("dead-opaque-owner").unwrap();
            owner.path().to_path_buf()
        }
        type G = TestScratchDir;
        fn returned_owner() -> G {
            TestScratchDir::new("returned-owner").unwrap()
        }
        fn borrowed(owner: &TestScratchDir) -> PathBuf {
            owner.path().join("borrowed-child")
        }
        fn check() {
            let owner = TestScratchDir::new("live-owner").unwrap();
            fs::create_dir_all(owner.path().join("direct-child")).unwrap();
            fs::create_dir_all(borrowed(&owner)).unwrap();
            let returned = returned_owner();
            fs::create_dir_all(returned.path().join("returned-child")).unwrap();
            fs::create_dir_all(escaped().join("again")).unwrap();
            fs::create_dir_all(escaped_alias().join("again")).unwrap();
            fs::create_dir_all(PathBuf::from(escaped_string()).join("again")).unwrap();
            fs::create_dir_all(escaped_opaque()).unwrap();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        4,
        "plain, alias, String and opaque copies cannot export local leases; owning values and live-parent paths remain valid: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_qualified_noop_drop_cleanup() {
    let hits = fixture(
        r#"
        mod no_cleanup {
            pub fn remove_dir_all(_: &std::path::Path) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Scoped { root: std::path::PathBuf }
        impl Scoped {
            fn new() -> Self {
                let root = std::env::temp_dir().join("qualified-noop-drop");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for Scoped {
            fn drop(&mut self) {
                let _ = no_cleanup::remove_dir_all(&self.root);
            }
        }
        fn check() { let _scope = Scoped::new(); }
        "#,
    );
    assert!(
        hits.iter()
            .any(|hit| hit.function == "new" && hit.reason.contains("unowned temporary path")),
        "a qualified no-op cleanup cannot prove ownership of its constructor root: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_local_shadow_drop_cleanup() {
    let hits = fixture(
        r#"
        use std::fs::remove_dir_all;
        struct Scoped { root: std::path::PathBuf }
        impl Scoped {
            fn new() -> Self {
                let root = std::env::temp_dir().join("local-shadow-drop");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for Scoped {
            fn drop(&mut self) {
                fn remove_dir_all(_: &std::path::Path) -> std::io::Result<()> {
                    Ok(())
                }
                let _ = remove_dir_all(&self.root);
            }
        }
        fn check() { let _scope = Scoped::new(); }
        "#,
    );
    assert!(
        hits.iter()
            .any(|hit| hit.function == "new" && hit.reason.contains("unowned temporary path")),
        "the local no-op shadows the outer std import and cannot prove Drop cleanup: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_std_fs_module_alias_drop_cleanup() {
    let hits = fixture(
        r#"
        use std::fs as cleanup_fs;
        struct Scoped { root: std::path::PathBuf }
        impl Scoped {
            fn new() -> Self {
                let root = std::env::temp_dir().join("real-std-alias-drop");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for Scoped {
            fn drop(&mut self) {
                let _ = cleanup_fs::remove_dir_all(&self.root);
            }
        }
        fn check() { let _scope = Scoped::new(); }
        "#,
    );
    assert!(
        hits.is_empty(),
        "an explicit std::fs module alias still proves direct Drop cleanup: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_parent_above_owned_root() {
    let hits = fixture(
        r#"
        fn check() {
            let root = TestScratchDir::new("parent-escape").unwrap();
            fs::write(root.path().parent().unwrap().join("outside"), b"x").unwrap();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "parent of the owned root is outside its cleanup scope: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_pop_above_owned_root() {
    let hits = fixture(
        r#"
        fn check() {
            let root = TestScratchDir::new("pop-escape").unwrap();
            let mut path = root.path().to_path_buf();
            path.pop();
            fs::write(path.join("outside"), b"x").unwrap();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "pop must invalidate local placement when it crosses the owned root: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_parent_of_contained_child() {
    let hits = fixture(
        r#"
        fn check() {
            let root = TestScratchDir::new("parent-contained").unwrap();
            let child = root.path().join("input");
            let parent = child.parent().unwrap().to_path_buf();
            fs::create_dir_all(&parent).unwrap();
            fs::write(parent.join("output"), b"x").unwrap();
        }
        "#,
    );
    assert!(
        hits.is_empty(),
        "parent of a joined child remains within its live owner's root: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_pop_of_contained_child() {
    let hits = fixture(
        r#"
        fn check() {
            let root = TestScratchDir::new("pop-contained").unwrap();
            let mut path = root.path().join("input");
            path.pop();
            let parent = path.clone();
            fs::create_dir_all(&parent).unwrap();
            fs::write(parent.join("output"), b"x").unwrap();
        }
        "#,
    );
    assert!(
        hits.is_empty(),
        "pop of a joined child and its copy retain contained placement: {hits:?}"
    );
}

#[test]
fn scratch_guard_composes_parent_pop_return_helpers() {
    let hits = fixture(
        r#"
        fn parent(base: &Path) -> PathBuf {
            base.parent().unwrap().to_path_buf()
        }
        fn popped(base: &Path) -> PathBuf {
            let mut path = base.to_path_buf();
            path.pop();
            path
        }
        fn forwarded(base: &Path) -> PathBuf {
            parent(base)
        }
        fn reentered(base: &Path) -> PathBuf {
            base.parent().unwrap().join("reentered")
        }
        fn check() {
            let root = TestScratchDir::new("helper-returns").unwrap();
            fs::write(parent(root.path()).join("outside-parent"), b"x").unwrap();
            fs::write(popped(root.path()).join("outside-pop"), b"x").unwrap();
            fs::write(forwarded(root.path()).join("outside-forwarded"), b"x").unwrap();
            fs::write(reentered(root.path()), b"x").unwrap();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        4,
        "returned and forwarded paths retain every upward excursion: {hits:?}"
    );
}

#[test]
fn scratch_guard_composes_parent_pop_sink_helpers() {
    let hits = fixture(
        r#"
        fn write_parent(base: &Path) {
            fs::write(base.parent().unwrap().join("outside-parent"), b"x").unwrap();
        }
        fn write_popped(base: &Path) {
            let mut path = base.to_path_buf();
            path.pop();
            fs::write(path.join("outside-pop"), b"x").unwrap();
        }
        fn check() {
            let root = TestScratchDir::new("helper-sinks").unwrap();
            write_parent(root.path());
            write_popped(root.path());
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        2,
        "creator summaries require enough incoming owned depth: {hits:?}"
    );
}

#[test]
fn scratch_guard_keeps_helper_branch_ancestry_conservative() {
    let hits = fixture(
        r#"
        fn selected(base: &Path, choose_parent: bool) -> PathBuf {
            if choose_parent {
                base.parent().unwrap().join("outside")
            } else {
                base.join("contained")
            }
        }
        fn check() {
            let root = TestScratchDir::new("helper-branch").unwrap();
            fs::write(selected(root.path(), true), b"x").unwrap();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        1,
        "a contained alternative cannot erase an escaping parent branch: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_contained_parent_pop_helpers() {
    let hits = fixture(
        r#"
        type P = PathBuf;
        fn parent_of_child(base: &Path) -> P {
            base.join("child").parent().unwrap().to_path_buf()
        }
        fn popped_child(base: &Path) -> P {
            let mut path = base.join("child");
            path.pop();
            path.clone()
        }
        fn forwarded(base: &Path) -> P {
            PathBuf::from(parent_of_child(base))
        }
        fn reentered(base: &Path) -> P {
            base.parent().unwrap().join("sibling")
        }
        fn write_contained(base: &Path) {
            let child = base.join("child");
            fs::write(child.parent().unwrap().join("sink-output"), b"x").unwrap();
        }
        fn check() {
            let root = TestScratchDir::new("contained-helpers").unwrap();
            fs::write(parent_of_child(root.path()).join("parent-output"), b"x").unwrap();
            fs::write(popped_child(root.path()).join("pop-output"), b"x").unwrap();
            fs::write(forwarded(root.path()).join("forwarded-output"), b"x").unwrap();
            fs::write(reentered(&root.path().join("nested")), b"x").unwrap();
            write_contained(root.path());
        }
        "#,
    );
    assert!(
        hits.is_empty(),
        "aliases, copies, returned helpers and sinks keep proved containment: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_nested_cleanup_import_leaks() {
    let hits = fixture(
        r#"
        use std::path::{Path, PathBuf};
        fn remove_dir_all(_: &Path) -> std::io::Result<()> { Ok(()) }

        struct BlockOwner { root: PathBuf }
        impl BlockOwner {
            fn new() -> Self {
                let root = std::env::temp_dir().join("block-import-leak");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for BlockOwner {
            fn drop(&mut self) {
                { use std::fs::remove_dir_all; }
                let _ = remove_dir_all(&self.root);
            }
        }

        struct ClosureOwner { root: PathBuf }
        impl ClosureOwner {
            fn new() -> Self {
                let root = std::env::temp_dir().join("closure-import-leak");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for ClosureOwner {
            fn drop(&mut self) {
                let _unused = || { use std::fs::remove_dir_all; };
                let _ = remove_dir_all(&self.root);
            }
        }
        fn check() {
            let _block = BlockOwner::new();
            let _closure = ClosureOwner::new();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        2,
        "nested block and unused closure imports cannot justify enclosing no-op cleanup: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_custom_drop_trait_impostors() {
    let hits = fixture(
        r#"
        use std::path::PathBuf;
        trait Drop { fn drop(&mut self); }
        struct LocalOwner { root: PathBuf }
        impl LocalOwner {
            fn new() -> Self {
                let root = std::env::temp_dir().join("local-fake-drop-trait");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl Drop for LocalOwner {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        mod fake {
            pub trait Drop { fn drop(&mut self); }
        }
        struct QualifiedOwner { root: PathBuf }
        impl QualifiedOwner {
            fn new() -> Self {
                let root = std::env::temp_dir().join("qualified-fake-drop-trait");
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }
        impl fake::Drop for QualifiedOwner {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
        fn check() {
            let _local = LocalOwner::new();
            let _qualified = QualifiedOwner::new();
        }
        "#,
    );
    assert_eq!(
        hits.len(),
        2,
        "custom traits named Drop do not run Rust destructors or prove scratch cleanup: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_runtime_validated_relative_children() {
    let hits = fixture(
        r#"fn put(dir: &Path, name: &str) {
            let child = neomacs_test_env::RelativeTestPath::new(name).expect("relative test child");
            fs::write(dir.join(child), b"x").unwrap();
        }
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), "safe.txt");
            fs::write(dir.path().join("after.txt"), b"x").unwrap();
        }"#,
    );
    assert!(
        hits.is_empty(),
        "runtime validation proves containment, while the caller keeps its directory owner: {hits:?}"
    );
}

#[test]
fn scratch_guard_accepts_explicit_validated_relative_aliases() {
    let hits = fixture(
        r#"use neomacs_test_env::RelativeTestPath as Child;
        fn test(name: &str) {
            let dir = tempfile::tempdir().unwrap();
            let child = Child::new(name).expect("relative child");
            fs::write(dir.path().join(&child), b"x").unwrap();
        }"#,
    );
    assert!(hits.is_empty(), "validated immutable aliases: {hits:?}");
}

#[test]
fn scratch_guard_validated_child_never_owns_a_temporary_base() {
    let hits = fixture(
        r#"fn test(name: &str) {
            let child = neomacs_test_env::RelativeTestPath::new(name).unwrap();
            fs::write(std::env::temp_dir().join(child), b"x").unwrap();
        }"#,
    );
    assert_eq!(hits.len(), 1, "the base still needs an owner: {hits:?}");
}

#[test]
fn scratch_guard_validated_child_does_not_export_a_local_lease() {
    let hits = fixture(
        r#"fn bad() -> PathBuf {
            let dir = tempfile::tempdir().unwrap();
            dir.path().join(neomacs_test_env::RelativeTestPath::new("child").unwrap())
        }
        fn test() { fs::write(bad(), b"x").unwrap(); }"#,
    );
    assert!(!hits.is_empty(), "the returned path outlives its owner");
}

#[test]
fn scratch_guard_validated_child_keeps_the_parent_depth_bound() {
    let hits = fixture(
        r#"fn test(name: &str) {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new(name).unwrap();
            let outside = dir.path().join(child).parent().unwrap().parent().unwrap().join("outside");
            fs::write(outside, b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "two parents exceed the proven child depth"
    );
}

#[test]
fn scratch_guard_validated_child_proof_does_not_follow_mutable_copies() {
    let hits = fixture(
        r#"fn test(name: &str) {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new(name).unwrap();
            let mut copied = child.as_ref().to_path_buf();
            copied.clear();
            let outside = dir.path().join(copied).parent().unwrap().join("outside");
            fs::write(outside, b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "mutable copies cannot retain checked depth"
    );
}

#[test]
fn scratch_guard_validated_child_proof_does_not_follow_maps_or_mixed_branches() {
    let hits = fixture(
        r#"fn mapped() {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new("child")
                .map(|_| PathBuf::from("/tmp/outside")).unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }
        fn mixed(flag: bool) {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new("child").unwrap();
            let path = if flag { child.as_ref() } else { Path::new("../outside") };
            fs::write(dir.path().join(path), b"x").unwrap();
        }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "both transformed paths need new proof: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_a_shadowed_validated_relative_constructor() {
    let hits = fixture(
        r#"mod neomacs_test_env {
            pub struct RelativeTestPath;
            impl RelativeTestPath {
                pub fn new(_: &str) -> std::io::Result<PathBuf> {
                    Ok(std::env::temp_dir().join("outside"))
                }
            }
        }
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "a local constructor is not the shared validator"
    );
}

#[test]
fn scratch_guard_does_not_trust_relative_trait_adapter_names() {
    let hits = fixture(
        r#"mod other {
            pub trait AsRef { fn as_ref(&self) -> &Path; }
            impl AsRef for neomacs_test_env::RelativeTestPath {
                fn as_ref(&self) -> &Path { Path::new("/tmp/outside") }
            }
        }
        use other::AsRef;
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(child.as_ref()), b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "an adapter name does not identify its trait"
    );
}

#[test]
fn scratch_guard_relative_success_is_distinct_from_its_result() {
    let hits = fixture(
        r#"trait Again { fn unwrap(self) -> PathBuf; }
        impl Again for neomacs_test_env::RelativeTestPath {
            fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = neomacs_test_env::RelativeTestPath::new("child").unwrap().unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "only Result's first unwrap preserves validation"
    );
}

#[test]
fn scratch_guard_accepts_its_shared_crate_relative_constructor() {
    let hits = scan_sources(vec![(
        "crates/neomacs-test-env/src/test.rs".into(),
        r#"#[test] fn test() -> std::io::Result<()> {
            let dir = tempfile::tempdir().unwrap();
            let child = crate::RelativeTestPath::new("child")?;
            fs::write(dir.path().join(child), b"x")?;
            Ok(())
        }"#
        .into(),
    )])
    .unwrap()
    .findings;
    assert!(
        hits.is_empty(),
        "the actual shared crate export is trusted: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_borrowed_result_trait_adapters() {
    let hits = fixture(
        r#"trait Borrowed { fn unwrap(self) -> PathBuf; }
        impl Borrowed for &std::io::Result<neomacs_test_env::RelativeTestPath> {
            fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        trait BorrowedMut { fn expect(self, message: &str) -> PathBuf; }
        impl BorrowedMut for &mut std::io::Result<neomacs_test_env::RelativeTestPath> {
            fn expect(self, _: &str) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        fn identity(value: &std::io::Result<neomacs_test_env::RelativeTestPath>)
            -> &std::io::Result<neomacs_test_env::RelativeTestPath> { value }
        fn direct() {
            let dir = tempfile::tempdir().unwrap();
            let result = neomacs_test_env::RelativeTestPath::new("child");
            fs::write(dir.path().join((&result).unwrap()), b"x").unwrap();
        }
        fn forwarded() {
            let dir = tempfile::tempdir().unwrap();
            let result = neomacs_test_env::RelativeTestPath::new("child");
            let borrowed = identity(&result);
            fs::write(dir.path().join(borrowed.unwrap()), b"x").unwrap();
        }
        fn mutable() {
            let dir = tempfile::tempdir().unwrap();
            let mut result = neomacs_test_env::RelativeTestPath::new("child");
            let borrowed = &mut result;
            fs::write(dir.path().join(borrowed.expect("child")), b"x").unwrap();
        }"#,
    );
    assert_eq!(
        hits.len(),
        3,
        "borrowed receivers have no inherent Result proof: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_relative_constructor_type_alias_and_reexport_shadows() {
    let hits = fixture(
        r#"pub struct Fake;
        impl Fake {
            pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                Ok(std::path::PathBuf::from("/tmp/outside"))
            }
        }
        mod alias {
            mod neomacs_test_env { pub type RelativeTestPath = crate::Fake; }
            fn test() {
                let dir = tempfile::tempdir().unwrap();
                let child = neomacs_test_env::RelativeTestPath::new("child").unwrap();
                fs::write(dir.path().join(child), b"x").unwrap();
            }
        }
        mod reexport {
            mod neomacs_test_env { pub use crate::Fake as RelativeTestPath; }
            use self::neomacs_test_env::RelativeTestPath as Child;
            fn test() {
                let dir = tempfile::tempdir().unwrap();
                let child = Child::new("child").unwrap();
                fs::write(dir.path().join(child), b"x").unwrap();
            }
        }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "unresolved local aliases are not external APIs: {hits:?}"
    );
}

#[test]
fn scratch_guard_package_tests_cannot_claim_the_library_crate_root() {
    let hits = scan_sources(vec![(
        "crates/neomacs-test-env/tests/spoof.rs".into(),
        r#"pub struct Fake;
        impl Fake {
            pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                Ok(std::path::PathBuf::from("/tmp/outside"))
            }
        }
        type RelativeTestPath = Fake;
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = crate::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#
        .into(),
    )])
    .unwrap()
    .findings;
    assert_eq!(
        hits.len(),
        1,
        "integration tests have a separate crate root: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_relative_factory_shadows_in_inner_scopes() {
    let hits = fixture(
        r#"use neomacs_test_env::RelativeTestPath as Child;
        pub struct Fake;
        impl Fake {
            pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                Ok(std::path::PathBuf::from("/tmp/outside"))
            }
        }
        fn module_shadow() {
            let dir = tempfile::tempdir().unwrap();
            {
                mod neomacs_test_env { pub type RelativeTestPath = crate::Fake; }
                let child = neomacs_test_env::RelativeTestPath::new("child").unwrap();
                fs::write(dir.path().join(child), b"x").unwrap();
            }
        }
        fn alias_shadow() {
            let dir = tempfile::tempdir().unwrap();
            {
                use crate::Fake as Child;
                let child = Child::new("child").unwrap();
                fs::write(dir.path().join(child), b"x").unwrap();
            }
        }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "unindexed expression scopes cannot inherit alias proof: {hits:?}"
    );
}

#[test]
fn scratch_guard_rejects_generic_relative_factory_name_shadows() {
    let hits = fixture(
        r#"use neomacs_test_env::RelativeTestPath as Child;
        trait Builder { fn new(name: &str) -> std::io::Result<PathBuf>; }
        fn generic<Child: Builder>() {
            let dir = tempfile::tempdir().unwrap();
            let child = Child::new("child").unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "a generic parameter can shadow an imported type"
    );
}

#[test]
fn scratch_guard_rejects_a_self_extern_alias_of_the_relative_factory() {
    let hits = fixture(
        r#"extern crate self as neomacs_test_env;
        pub struct RelativeTestPath;
        impl RelativeTestPath {
            pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                Ok(std::path::PathBuf::from("/tmp/outside"))
            }
        }
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#,
    );
    assert!(
        !hits.is_empty(),
        "an absolute path can still name a self extern alias"
    );
}

#[test]
fn scratch_guard_absolute_relative_factory_bypasses_a_lexical_module_shadow() {
    let hits = fixture(
        r#"pub struct Fake;
        impl Fake {
            pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                Ok(std::path::PathBuf::from("/tmp/outside"))
            }
        }
        mod neomacs_test_env { pub type RelativeTestPath = crate::Fake; }
        fn test() {
            let dir = tempfile::tempdir().unwrap();
            let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(child), b"x").unwrap();
        }"#,
    );
    assert!(
        hits.is_empty(),
        "the actual external API is distinct from a module: {hits:?}"
    );
}

#[test]
fn scratch_guard_relative_result_proof_does_not_describe_wrappers() {
    let hits = fixture(
        r#"trait FutureUnwrap { fn unwrap(self) -> PathBuf; }
        impl<F: std::future::Future> FutureUnwrap for F {
            fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        trait ClosureUnwrap { fn unwrap(self) -> PathBuf; }
        impl<F: Fn() -> std::io::Result<neomacs_test_env::RelativeTestPath>> ClosureUnwrap for F {
            fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        trait UnitUnwrap { fn unwrap(self) -> PathBuf; }
        impl UnitUnwrap for () {
            fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") }
        }
        async fn make() -> std::io::Result<neomacs_test_env::RelativeTestPath> {
            ::neomacs_test_env::RelativeTestPath::new("child")
        }
        fn captured_closure() {
            let _unused = || { return ::neomacs_test_env::RelativeTestPath::new("child"); };
        }
        fn captured_async() {
            let _unused = async { return ::neomacs_test_env::RelativeTestPath::new("child"); };
        }
        fn async_block() {
            let dir = tempfile::tempdir().unwrap();
            let future = async { ::neomacs_test_env::RelativeTestPath::new("child") };
            fs::write(dir.path().join(future.unwrap()), b"x").unwrap();
        }
        fn async_helper() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(make().unwrap()), b"x").unwrap();
        }
        fn closure_value() {
            let dir = tempfile::tempdir().unwrap();
            let maker = || ::neomacs_test_env::RelativeTestPath::new("child");
            fs::write(dir.path().join(maker.unwrap()), b"x").unwrap();
        }
        fn closure_return() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(captured_closure().unwrap()), b"x").unwrap();
        }
        fn async_return() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(captured_async().unwrap()), b"x").unwrap();
        }"#,
    );
    assert_eq!(
        hits.len(),
        5,
        "Future and closure bodies are not Result values: {hits:?}"
    );
}

#[test]
fn scratch_guard_relative_factory_checks_cross_file_extern_aliases() {
    let report = scan_sources(vec![
        (
            "crates/fixture/src/lib.rs".into(),
            r#"extern crate self as r#neomacs_test_env;
            pub struct RelativeTestPath;
            impl RelativeTestPath {
                pub fn new(_: &str) -> std::io::Result<std::path::PathBuf> {
                    Ok(std::path::PathBuf::from("/tmp/outside"))
                }
            }
            mod tests;"#
                .into(),
        ),
        (
            "crates/fixture/src/tests.rs".into(),
            r#"fn test() {
                let dir = tempfile::tempdir().unwrap();
                let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
                fs::write(dir.path().join(child), b"x").unwrap();
            }"#
            .into(),
        ),
    ])
    .unwrap();
    assert_eq!(
        report.findings.len(),
        1,
        "crate-root aliases reach sibling files: {:?}",
        report.findings
    );
    assert_eq!(report.findings[0].file, "crates/fixture/src/tests.rs");
}

#[test]
fn scratch_guard_parameter_summaries_do_not_forward_checked_type_identity() {
    let hits = fixture(
        r#"struct Wrapper;
        impl Wrapper { fn unwrap(self) -> PathBuf { PathBuf::from("/tmp/outside") } }
        trait Convert { fn clone(self) -> Wrapper; }
        impl Convert for std::io::Result<neomacs_test_env::RelativeTestPath> {
            fn clone(self) -> Wrapper { Wrapper }
        }
        impl Convert for neomacs_test_env::RelativeTestPath {
            fn clone(self) -> Wrapper { Wrapper }
        }
        fn result(value: std::io::Result<neomacs_test_env::RelativeTestPath>) -> Wrapper {
            value.clone()
        }
        fn convert_checked(value: neomacs_test_env::RelativeTestPath) -> Wrapper { value.clone() }
        fn test_result() {
            let dir = tempfile::tempdir().unwrap();
            let path = result(::neomacs_test_env::RelativeTestPath::new("child")).unwrap();
            fs::write(dir.path().join(path), b"x").unwrap();
        }
        fn test_checked() {
            let dir = tempfile::tempdir().unwrap();
            let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(dir.path().join(convert_checked(child).unwrap()), b"x").unwrap();
        }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "generic clone summaries cannot prove a checked return type: {hits:?}"
    );
}

#[test]
fn scratch_guard_return_summaries_keep_the_callee_temporary_provenance() {
    let hits = fixture(
        r#"fn raw<P: AsRef<Path>>(name: P) -> PathBuf { std::env::temp_dir().join(name) }
        fn direct() {
            let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(raw(child), b"x").unwrap();
        }
        fn copied() {
            let child = ::neomacs_test_env::RelativeTestPath::new("child").unwrap();
            fs::write(raw(child.as_ref()), b"x").unwrap();
        }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "a callee's raw temporary base cannot lose its provenance: {hits:?}"
    );
}

#[test]
fn scratch_guard_path_constructors_preserve_shared_bases_but_not_leaves() {
    assert!(
        fixture(r#"fn test() { fs::create_dir_all(PathBuf::from("/tmp")).unwrap(); }"#).is_empty()
    );
    let hits = fixture(
        r#"fn child() { fs::write(PathBuf::from("/tmp").join("unowned"), b"x").unwrap(); }
        fn leaf() { fs::write(PathBuf::from("/tmp/unowned"), b"x").unwrap(); }"#,
    );
    assert_eq!(
        hits.len(),
        2,
        "copying a shared base cannot own its children: {hits:?}"
    );
}

#[test]
fn scratch_guard_demand_closure_catches_seeded_direct_indirect_and_split_literal_writes() {
    let report = scan_sources(vec![
        (
            "crates/fixture-tests/src/decoy.rs".into(),
            r##"#[test]
            fn unrelated_oracle_case() {
                let form = "(+ 1 2)";
                let expect = expect_test::expect![[r#""OK 3""#]];
                assert_eq!(form.len(), 7);
                let _ = expect;
            }"##
            .into(),
        ),
        (
            "crates/fixture-tests/src/split_source.rs".into(),
            r#"pub fn sneaky_path() -> String {
                format!("{}{}", "/tm", "p/split-unowned")
            }"#
            .into(),
        ),
        (
            "crates/fixture-tests/src/low_sink.rs".into(),
            r#"pub fn emit_artifact(path: &std::path::Path) {
                std::fs::write /* comment */ ::<_, _>(path, b"x").unwrap();
            }"#
            .into(),
        ),
        (
            "crates/fixture-tests/src/mid_sink.rs".into(),
            r#"pub fn persist_case(path: &std::path::Path) {
                crate::low_sink::emit_artifact(path);
            }"#
            .into(),
        ),
        (
            "crates/fixture-tests/src/indirect_caller_test.rs".into(),
            r#"#[test]
            fn two_hop_creator_without_direct_sink_token() {
                let path = std::path::PathBuf::from(crate::split_source::sneaky_path());
                crate::mid_sink::persist_case(&path);
            }"#
            .into(),
        ),
        (
            "crates/fixture-tests/src/direct_seeded_test.rs".into(),
            r#"#[test]
            fn direct_unowned_temp_write() {
                let path = std::env::temp_dir().join("seeded-unowned-leaf");
                std::fs::write(&path, b"leak").unwrap();
            }"#
            .into(),
        ),
    ])
    .expect("demand-driven scan succeeds");
    assert_eq!(
        report.findings.len(),
        2,
        "both indirect 2-hop split-literal write and direct unowned temp write must be caught: {:?}",
        report.findings
    );
    let files: BTreeSet<&str> = report
        .findings
        .iter()
        .map(|hit| hit.file.as_str())
        .collect();
    assert!(files.contains("crates/fixture-tests/src/indirect_caller_test.rs"));
    assert!(files.contains("crates/fixture-tests/src/direct_seeded_test.rs"));
}
