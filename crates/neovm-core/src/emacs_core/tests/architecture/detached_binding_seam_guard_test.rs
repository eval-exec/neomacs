//! Architecture guard for the detached owner binding seam (PVM step 5b,
//! lead #23285: "owner binding stack and slab out of sync / unrooted").
//!
//! A detached parallel owner binds and unbinds admitted plain specials
//! between tickets. Its carrier's heap thread-locals are parked, so it must
//! never reach `note_root_overwrite` (gcfix #23148), and its slab record and
//! specpdl entry must be pushed and popped together. One seam does both:
//! `owner_bindings::DetachedOwnerBindings` (`bind`, `unbind_to`).
//!
//! The types close the seam first: the seam, its constructor
//! (`Context::detached_owner_bindings`) and the raw detached slab operations
//! are private to `owner_bindings`; the two crate-visible doors
//! (`Context::owner_detached_bind`, `Context::owner_detached_unbind_to`) each
//! take a proof only `parallel_exec::plain_reads` can make and nothing can
//! copy (`AdmittedBindTarget`, `AdmittedUnbindClock`). This guard is the
//! second line, and it fails closed:
//!
//! 1. every restricted name (the unnoted slab write, the seam's slab
//!    halves, the seam type and its constructor, the doors and their proof
//!    types) is MENTIONED only by the functions allowed to use it, keyed by
//!    file, impl and function. A mention is any identifier token anywhere in
//!    an item: a call, a method or function path used as a value (a function
//!    pointer, `map(Context::door)`), a `use .. as` rename, the tokens of a
//!    macro call at any nesting depth (braced blocks too), a `macro_rules!`
//!    body, an `include!`d file, an attribute's arguments, verbatim tokens;
//! 2. nothing reachable from the detached path, followed transitively by
//!    name through every function and item of the five files that carry it
//!    (`DETACHED_FILES`), mentions `note_root_overwrite`, a `TAGGED_HEAP`
//!    user, a noted slab writer or a serial binding path, with `use .. as`
//!    renames resolved.
//!
//! The scan walks `neovm-eval`'s module tree from `lib.rs` (`mod` items,
//! `#[path]`, inline modules), so a production file in a directory named
//! `tests` is scanned, and an unresolvable module or `include!` fails the
//! guard. It skips only items gated `#[test]`, `#[cfg(test)]` or
//! `#[cfg(all(.., test, ..))]`: `cfg(any(test, ..))` compiles in other
//! builds and is scanned. The restricted names are private or `pub(crate)`
//! to `neovm-eval`, so no other crate can name them.
//!
//! Negative cases: `the_seam_scan_rejects_every_planted_bypass` plants the
//! 28 bypass shapes of the step 5b review (function pointers, nested and
//! braced macro calls, `macro_rules!` items, `cfg(any(test, ..))`, a
//! `#[path]` file under `tests/`, same-named functions in other impls and
//! files, renamed imports, a forbidden call one helper below the seam, the
//! VM's detached helpers) and must fail on every one.

use std::collections::{BTreeMap, BTreeSet};

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_root;

const CRATE: &str = "neovm-eval";
const OWNER_BINDINGS: &str = "emacs_core/runtime/eval/owner_bindings.rs";
const PLAIN_READS: &str = "emacs_core/runtime/eval/parallel_exec/plain_reads.rs";
const VM: &str = "emacs_core/runtime/bytecode/vm.rs";
const OWNER_LOCAL: &str = "emacs_core/runtime/eval/parallel_entry/owner_local.rs";
const OWNER_MODE: &str = "emacs_core/runtime/bytecode/owner_mode.rs";

/// Each restricted name and the `(file, function)` items allowed to mention
/// it. A function is `Type::name` in an inherent impl, `<Type as Trait>::name`
/// in a trait impl, `Trait::name` in a trait, `name` for a free function;
/// inline modules and enclosing functions prefix it with `outer::`.
const RESTRICTED: &[(&str, &[(&str, &str)])] = &[
    (
        "replace_default_slot_unnoted",
        &[
            (OWNER_BINDINGS, "OwnerSlab::replace_default_slot"),
            (OWNER_BINDINGS, "OwnerSlab::push_default_binding_detached"),
            (OWNER_BINDINGS, "OwnerSlab::pop_default_binding_detached"),
        ],
    ),
    (
        "push_default_binding_detached",
        &[(OWNER_BINDINGS, "DetachedOwnerBindings::bind")],
    ),
    (
        "pop_default_binding_detached",
        &[(OWNER_BINDINGS, "DetachedOwnerBindings::unbind_to")],
    ),
    (
        "detached_poppable",
        &[(OWNER_BINDINGS, "DetachedOwnerBindings::unbind_to")],
    ),
    (
        "DetachedOwnerBindings",
        &[(OWNER_BINDINGS, "Context::detached_owner_bindings")],
    ),
    (
        "detached_owner_bindings",
        &[
            (OWNER_BINDINGS, "Context::owner_detached_bind"),
            (OWNER_BINDINGS, "Context::owner_detached_unbind_to"),
        ],
    ),
    (
        "owner_detached_bind",
        &[
            (PLAIN_READS, "owner_bind_resolved"),
            (PLAIN_READS, "OwnerPlainReads::bind"),
        ],
    ),
    (
        "owner_detached_unbind_to",
        &[(PLAIN_READS, "Context::owner_plain_unbind")],
    ),
    (
        "AdmittedBindTarget",
        &[
            (OWNER_BINDINGS, "DetachedOwnerBindings::bind"),
            (OWNER_BINDINGS, "Context::owner_detached_bind"),
            (PLAIN_READS, "owner_bind_resolved"),
            (PLAIN_READS, "OwnerPlainReads::bind"),
        ],
    ),
    (
        "AdmittedUnbindClock",
        &[
            (OWNER_BINDINGS, "Context::owner_detached_unbind_to"),
            (PLAIN_READS, "Context::owner_plain_unbind"),
        ],
    ),
];

/// Where the detached path starts: the VM's owner `VarBind` and `Unbind`
/// helpers and every door into the seam.
const DETACHED_ROOTS: &[(&str, &str)] = &[
    (VM, "Vm::owner_var_bind_detached"),
    (VM, "Vm::owner_plain_unbind"),
    (PLAIN_READS, "owner_bind_resolved"),
    (PLAIN_READS, "OwnerPlainReads::bind"),
    (PLAIN_READS, "Context::owner_plain_unbind"),
    (OWNER_BINDINGS, "Context::owner_detached_bind"),
    (OWNER_BINDINGS, "Context::owner_detached_unbind_to"),
];

/// The files the detached path is followed through.
const DETACHED_FILES: [&str; 5] = [VM, PLAIN_READS, OWNER_BINDINGS, OWNER_LOCAL, OWNER_MODE];

/// What the detached path may not mention.
const FORBIDDEN_ON_DETACHED: [&str; 14] = [
    "note_root_overwrite",
    "note_root_overwrite_while_marking",
    "note_dropped",
    "with_tagged_heap",
    "replace_default_slot",
    "set_slot",
    "replace_undo",
    "pop_default_binding",
    "unbind_owner_binding",
    "specbind_owner",
    "try_specbind",
    "push_specpdl_with",
    "publish_owner_binding",
    "TAGGED_HEAP",
];

/// `cfg` predicates that compile only in test builds: `test` and
/// `all(.., test, ..)`. `any(test, ..)` and `not(..)` compile elsewhere.
fn cfg_is_test_only(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|predicates| predicates.iter().any(cfg_is_test_only)),
        _ => false,
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("test")
            || (attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_is_test_only(&meta)))
    })
}

fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attribute| {
        if !attribute.path().is_ident("path") {
            return None;
        }
        match &attribute.meta {
            syn::Meta::NameValue(syn::MetaNameValue {
                value:
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(path),
                        ..
                    }),
                ..
            }) => Some(path.value()),
            _ => panic!("unsupported #[path] form: fail closed"),
        }
    })
}

/// `a/b/../c` -> `a/c`.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts
                    .pop()
                    .unwrap_or_else(|| panic!("path {path} leaves the crate: fail closed"));
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

fn dir_of(file: &str) -> String {
    file.rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_owned())
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The crate's sources: the files on disk, with planted overrides.
struct Sources {
    src: std::path::PathBuf,
    overlay: BTreeMap<String, String>,
}

impl Sources {
    fn on_disk() -> Self {
        Self {
            src: production_source_root(CRATE).src,
            overlay: BTreeMap::new(),
        }
    }

    fn get(&self, relative: &str) -> Option<String> {
        if let Some(source) = self.overlay.get(relative) {
            return Some(source.clone());
        }
        std::fs::read_to_string(self.src.join(relative)).ok()
    }

    fn exists(&self, relative: &str) -> bool {
        self.overlay.contains_key(relative) || self.src.join(relative).is_file()
    }

    /// Plant SNIPPET at the end of FILE.
    fn append(&mut self, file: &str, snippet: &str) {
        let mut source = self.get(file).expect("planted file exists");
        source.push('\n');
        source.push_str(snippet);
        self.overlay.insert(file.to_owned(), source);
    }

    /// Plant SNIPPET as the first statement of the function whose
    /// signature starts at ANCHOR in FILE.
    fn plant_in_fn(&mut self, file: &str, anchor: &str, snippet: &str) {
        let mut source = self.get(file).expect("planted file exists");
        assert_eq!(
            source.matches(anchor).count(),
            1,
            "anchor {anchor} in {file}"
        );
        let at = source.find(anchor).expect("anchor");
        let body = at + source[at..].find(" {\n").expect("function body") + 3;
        source.insert_str(body, &format!("{snippet}\n"));
        self.overlay.insert(file.to_owned(), source);
    }
}

/// One item that can mention names: a function, or any other item.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ItemKey {
    file: String,
    item: String,
}

/// What one file contributes.
#[derive(Default)]
struct FileIndex {
    /// Item -> identifier -> mentions.
    mentions: BTreeMap<String, BTreeMap<String, usize>>,
    /// Name -> the items it defines (functions, constants, macros, ...).
    defs: BTreeMap<String, BTreeSet<String>>,
    /// `use X as Y`: Y -> X.
    aliases: BTreeMap<String, String>,
    /// Child module files: (file, the directory its own `mod` items use).
    children: Vec<(String, String)>,
}

struct Indexer<'a> {
    sources: &'a Sources,
    file: String,
    /// Where `mod x;` resolves in the current (inline) module.
    child_dir: Vec<String>,
    /// Where `#[path]` resolves in the current (inline) module.
    path_dir: Vec<String>,
    /// The enclosing item names: inline modules, impls, functions.
    scope: Vec<String>,
    /// The item mentions are charged to.
    current: Vec<String>,
    index: FileIndex,
}

impl Indexer<'_> {
    fn record(&mut self, ident: String) {
        let item = self
            .current
            .last()
            .cloned()
            .unwrap_or_else(|| join_scope(&self.scope, "<file>"));
        *self
            .index
            .mentions
            .entry(item)
            .or_default()
            .entry(ident)
            .or_default() += 1;
    }

    fn walk_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        let tokens: Vec<_> = tokens.into_iter().collect();
        for (i, token) in tokens.iter().enumerate() {
            match token {
                proc_macro2::TokenTree::Ident(ident) => {
                    if ident == "include"
                        && matches!(tokens.get(i + 1), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '!')
                        && let Some(proc_macro2::TokenTree::Group(group)) = tokens.get(i + 2)
                    {
                        self.include(group.stream());
                    }
                    self.record(ident.to_string());
                }
                proc_macro2::TokenTree::Group(group) => self.walk_tokens(group.stream()),
                _ => {}
            }
        }
    }

    /// `include!("file")`: its tokens are this item's.
    fn include(&mut self, argument: proc_macro2::TokenStream) {
        let path: syn::LitStr = syn::parse2(argument)
            .unwrap_or_else(|_| panic!("non-literal include! in {}: fail closed", self.file));
        let relative = normalize(&join(&dir_of(&self.file), &path.value()));
        let source = self
            .sources
            .get(&relative)
            .unwrap_or_else(|| panic!("include! of missing {relative}: fail closed"));
        let tokens: proc_macro2::TokenStream = source
            .parse()
            .unwrap_or_else(|_| panic!("include! of untokenizable {relative}: fail closed"));
        self.walk_tokens(tokens);
    }

    /// Charge the mentions made while running F to ITEM; ITEM's own name
    /// (its definition) is not a mention.
    fn within(&mut self, name: Option<&str>, label: &str, f: impl FnOnce(&mut Self)) {
        let parent = self.current.last().cloned();
        let item = match &parent {
            Some(parent) => format!("{parent}::{label}"),
            None => join_scope(&self.scope, label),
        };
        if let Some(name) = name {
            self.index
                .defs
                .entry(name.to_owned())
                .or_default()
                .insert(item.clone());
        }
        self.current.push(item.clone());
        f(self);
        self.current.pop();
        if let Some(name) = name
            && let Some(counts) = self.index.mentions.get_mut(&item)
            && let Some(count) = counts.get_mut(name)
        {
            *count -= 1;
            if *count == 0 {
                counts.remove(name);
            }
        }
    }

    fn module(&mut self, module: &syn::ItemMod) {
        let name = module.ident.to_string();
        match &module.content {
            Some((_, items)) => {
                let child = join(self.child_dir.last().expect("child dir"), &name);
                self.child_dir.push(child.clone());
                self.path_dir.push(child);
                self.scope.push(name);
                for item in items {
                    self.visit_item(item);
                }
                self.scope.pop();
                self.path_dir.pop();
                self.child_dir.pop();
            }
            None => {
                let (file, children) = if let Some(path) = path_attr(&module.attrs) {
                    let file = normalize(&join(self.path_dir.last().expect("path dir"), &path));
                    let children = dir_of(&file);
                    (file, children)
                } else {
                    let dir = self.child_dir.last().expect("child dir");
                    let flat = join(dir, &format!("{name}.rs"));
                    let nested = join(dir, &format!("{name}/mod.rs"));
                    match (self.sources.exists(&flat), self.sources.exists(&nested)) {
                        (true, false) => (flat, join(dir, &name)),
                        (false, true) => (nested, join(dir, &name)),
                        _ => panic!(
                            "module `{name}` in {} resolves to neither or both of {flat} and \
                             {nested}: fail closed",
                            self.file
                        ),
                    }
                };
                self.index.children.push((file, children));
            }
        }
    }
}

fn join_scope(scope: &[String], label: &str) -> String {
    let mut parts = scope.to_vec();
    parts.push(label.to_owned());
    parts.join("::")
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map_or_else(|| "<type>".to_owned(), |segment| segment.ident.to_string()),
        syn::Type::Reference(reference) => type_name(&reference.elem),
        syn::Type::Paren(paren) => type_name(&paren.elem),
        _ => "<type>".to_owned(),
    }
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .last()
        .map_or_else(|| "<path>".to_owned(), |segment| segment.ident.to_string())
}

impl<'ast> Visit<'ast> for Indexer<'_> {
    fn visit_ident(&mut self, ident: &'ast proc_macro2::Ident) {
        self.record(ident.to_string());
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.visit_path(&mac.path);
        if mac.path.is_ident("include") {
            self.include(mac.tokens.clone());
        }
        self.walk_tokens(mac.tokens.clone());
    }

    fn visit_meta_list(&mut self, list: &'ast syn::MetaList) {
        self.visit_path(&list.path);
        self.walk_tokens(list.tokens.clone());
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if let syn::Expr::Verbatim(tokens) = expr {
            self.walk_tokens(tokens.clone());
        }
        visit::visit_expr(self, expr);
    }

    fn visit_type(&mut self, ty: &'ast syn::Type) {
        if let syn::Type::Verbatim(tokens) = ty {
            self.walk_tokens(tokens.clone());
        }
        visit::visit_type(self, ty);
    }

    fn visit_pat(&mut self, pat: &'ast syn::Pat) {
        if let syn::Pat::Verbatim(tokens) = pat {
            self.walk_tokens(tokens.clone());
        }
        visit::visit_pat(self, pat);
    }

    fn visit_use_rename(&mut self, rename: &'ast syn::UseRename) {
        self.index
            .aliases
            .insert(rename.rename.to_string(), rename.ident.to_string());
        visit::visit_use_rename(self, rename);
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        match item {
            syn::Item::Fn(function) => {
                if test_only(&function.attrs) {
                    return;
                }
                let name = function.sig.ident.to_string();
                self.within(Some(&name), &name.clone(), |this| {
                    visit::visit_item_fn(this, function);
                });
            }
            syn::Item::Impl(imp) => {
                if test_only(&imp.attrs) {
                    return;
                }
                let ty = type_name(&imp.self_ty);
                let prefix = match &imp.trait_ {
                    Some((path, _)) => format!("<{ty} as {}>", path_name(path)),
                    None => ty,
                };
                // The impl header names the type; only the items mention.
                self.scope.push(prefix);
                for attr in &imp.attrs {
                    self.visit_attribute(attr);
                }
                for item in &imp.items {
                    self.visit_impl_item(item);
                }
                self.scope.pop();
            }
            syn::Item::Trait(tr) => {
                if test_only(&tr.attrs) {
                    return;
                }
                let name = tr.ident.to_string();
                self.within(Some(&name), &format!("<trait {name}>"), |this| {
                    for attr in &tr.attrs {
                        this.visit_attribute(attr);
                    }
                    for bound in &tr.supertraits {
                        this.visit_type_param_bound(bound);
                    }
                });
                self.scope.push(name);
                for item in &tr.items {
                    self.visit_trait_item(item);
                }
                self.scope.pop();
            }
            syn::Item::Mod(module) => {
                if test_only(&module.attrs) {
                    return;
                }
                for attr in &module.attrs {
                    self.visit_attribute(attr);
                }
                self.module(module);
            }
            syn::Item::Macro(mac) => {
                if test_only(&mac.attrs) {
                    return;
                }
                let name = mac.ident.as_ref().map(ToString::to_string);
                let label = match &name {
                    Some(name) => format!("<macro_rules {name}>"),
                    None => format!("<macro call {}>", path_name(&mac.mac.path)),
                };
                self.within(name.as_deref(), &label, |this| {
                    visit::visit_item_macro(this, mac);
                });
            }
            syn::Item::Use(item_use) => {
                if test_only(&item_use.attrs) {
                    return;
                }
                self.within(None, "<use>", |this| visit::visit_item_use(this, item_use));
            }
            syn::Item::Verbatim(tokens) => {
                self.within(None, "<verbatim>", |this| this.walk_tokens(tokens.clone()));
            }
            other => {
                let (attrs, name) = match other {
                    syn::Item::Const(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::Static(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::Struct(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::Enum(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::Union(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::Type(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::TraitAlias(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::ExternCrate(item) => (&item.attrs, Some(item.ident.to_string())),
                    syn::Item::ForeignMod(item) => (&item.attrs, None),
                    _ => panic!("unknown item kind in {}: fail closed", self.file),
                };
                if test_only(attrs) {
                    return;
                }
                let label = format!("<item {}>", name.as_deref().unwrap_or("extern"));
                self.within(name.as_deref(), &label, |this| {
                    visit::visit_item(this, other)
                });
            }
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        match item {
            syn::ImplItem::Fn(function) => {
                if test_only(&function.attrs) {
                    return;
                }
                let name = function.sig.ident.to_string();
                self.within(Some(&name), &name.clone(), |this| {
                    visit::visit_impl_item_fn(this, function);
                });
            }
            syn::ImplItem::Verbatim(tokens) => {
                self.within(None, "<verbatim>", |this| this.walk_tokens(tokens.clone()));
            }
            other => {
                let (attrs, name, label) = match other {
                    syn::ImplItem::Const(item) => {
                        (&item.attrs, Some(item.ident.to_string()), "<const>")
                    }
                    syn::ImplItem::Type(item) => {
                        (&item.attrs, Some(item.ident.to_string()), "<type>")
                    }
                    syn::ImplItem::Macro(item) => (&item.attrs, None, "<macro call>"),
                    _ => panic!("unknown impl item kind in {}: fail closed", self.file),
                };
                if test_only(attrs) {
                    return;
                }
                let label = format!("{label}{}", name.as_deref().unwrap_or(""));
                self.within(name.as_deref(), &label, |this| {
                    visit::visit_impl_item(this, other);
                });
            }
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(function) => {
                if test_only(&function.attrs) {
                    return;
                }
                let name = function.sig.ident.to_string();
                self.within(Some(&name), &name.clone(), |this| {
                    visit::visit_trait_item_fn(this, function);
                });
            }
            syn::TraitItem::Verbatim(tokens) => {
                self.within(None, "<verbatim>", |this| this.walk_tokens(tokens.clone()));
            }
            other => {
                self.within(None, "<trait item>", |this| {
                    visit::visit_trait_item(this, other);
                });
            }
        }
    }
}

/// Every reachable production file of the crate, indexed.
fn index_crate(sources: &Sources) -> BTreeMap<String, FileIndex> {
    let mut indexed = BTreeMap::new();
    let mut queue = vec![("lib.rs".to_owned(), String::new())];
    while let Some((file, child_dir)) = queue.pop() {
        if indexed.contains_key(&file) {
            continue;
        }
        let source = sources
            .get(&file)
            .unwrap_or_else(|| panic!("module file {file} is missing: fail closed"));
        let syntax = syn::parse_file(&source)
            .unwrap_or_else(|err| panic!("parse {file}: {err}: fail closed"));
        let mut indexer = Indexer {
            sources,
            file: file.clone(),
            child_dir: vec![child_dir],
            path_dir: vec![dir_of(&file)],
            scope: Vec::new(),
            current: Vec::new(),
            index: FileIndex::default(),
        };
        if !test_only(&syntax.attrs) {
            for attr in &syntax.attrs {
                indexer.visit_attribute(attr);
            }
            for item in &syntax.items {
                indexer.visit_item(item);
            }
        }
        let index = indexer.index;
        for (child, dir) in &index.children {
            queue.push((child.clone(), dir.clone()));
        }
        indexed.insert(file, index);
    }
    indexed
}

fn mentions_of<'a>(
    crate_index: &'a BTreeMap<String, FileIndex>,
    key: &ItemKey,
) -> Option<&'a BTreeMap<String, usize>> {
    crate_index.get(&key.file)?.mentions.get(&key.item)
}

/// Rule 1: who mentions a restricted name outside its allowed items.
fn restricted_violations(crate_index: &BTreeMap<String, FileIndex>) -> Vec<String> {
    let mut found = Vec::new();
    for (file, index) in crate_index {
        for (item, mentions) in &index.mentions {
            for (name, allowed) in RESTRICTED {
                if mentions.contains_key(*name)
                    && !allowed
                        .iter()
                        .any(|(home, function)| home == file && function == item)
                {
                    found.push(format!("{file}: `{item}` mentions restricted `{name}`"));
                }
            }
        }
    }
    found
}

/// Rule 2: the detached path's closure, and what it mentions that it may
/// not.
fn detached_violations(crate_index: &BTreeMap<String, FileIndex>) -> Vec<String> {
    let aliases: BTreeMap<&str, &str> = DETACHED_FILES
        .iter()
        .filter_map(|file| crate_index.get(*file))
        .flat_map(|index| index.aliases.iter())
        .map(|(alias, original)| (alias.as_str(), original.as_str()))
        .collect();
    let resolve = |name: &str| -> String {
        let mut name = name;
        let mut hops = 0;
        while let Some(original) = aliases.get(name) {
            name = original;
            hops += 1;
            assert!(hops < 16, "alias cycle at {name}: fail closed");
        }
        name.to_owned()
    };
    let mut closure: BTreeSet<ItemKey> = DETACHED_ROOTS
        .iter()
        .map(|(file, item)| ItemKey {
            file: (*file).to_owned(),
            item: (*item).to_owned(),
        })
        .collect();
    let mut work: Vec<ItemKey> = closure.iter().cloned().collect();
    while let Some(key) = work.pop() {
        let Some(mentions) = mentions_of(crate_index, &key) else {
            continue;
        };
        for name in mentions.keys() {
            let name = resolve(name);
            for file in DETACHED_FILES {
                let Some(index) = crate_index.get(file) else {
                    continue;
                };
                for item in index.defs.get(&name).into_iter().flatten() {
                    let next = ItemKey {
                        file: file.to_owned(),
                        item: item.clone(),
                    };
                    if closure.insert(next.clone()) {
                        work.push(next);
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    for key in &closure {
        for name in mentions_of(crate_index, key)
            .into_iter()
            .flat_map(BTreeMap::keys)
        {
            let resolved = resolve(name);
            if FORBIDDEN_ON_DETACHED.contains(&resolved.as_str()) {
                found.push(format!(
                    "{}: detached `{}` mentions `{name}` ({resolved})",
                    key.file, key.item
                ));
            }
        }
    }
    found
}

/// Every violation of the clean or planted crate.
fn violations(sources: &Sources) -> Vec<String> {
    let crate_index = index_crate(sources);
    let mut found = restricted_violations(&crate_index);
    found.extend(detached_violations(&crate_index));
    found
}

#[test]
fn the_detached_binding_seam_is_closed_at_the_tip() {
    let sources = Sources::on_disk();
    let crate_index = index_crate(&sources);
    let found = restricted_violations(&crate_index);
    assert!(
        found.is_empty(),
        "a restricted name of the detached binding seam is used outside its \
         allowed functions: {found:#?}"
    );
    let found = detached_violations(&crate_index);
    assert!(
        found.is_empty(),
        "the detached binding path reaches the SATB note, the heap \
         thread-locals or a serial binding path (gcfix #23148): {found:#?}"
    );
    // Not vacuous: the walk reached the files, every allowed item exists
    // and mentions its name, and every root exists.
    assert!(
        crate_index.len() > 500,
        "the module walk reached only {} files",
        crate_index.len()
    );
    for (name, allowed) in RESTRICTED {
        for (file, item) in *allowed {
            let key = ItemKey {
                file: (*file).to_owned(),
                item: (*item).to_owned(),
            };
            assert!(
                mentions_of(&crate_index, &key).is_some_and(|m| m.contains_key(*name)),
                "{file}: `{item}` no longer mentions `{name}`: update this guard"
            );
        }
    }
    for (file, item) in DETACHED_ROOTS {
        let key = ItemKey {
            file: (*file).to_owned(),
            item: (*item).to_owned(),
        };
        assert!(
            mentions_of(&crate_index, &key).is_some(),
            "{file}: detached root `{item}` is gone: update this guard"
        );
    }
}

/// One planted bypass: its rule, a name, and the plant.
struct Probe {
    rule: &'static str,
    name: &'static str,
    plant: fn(&mut Sources),
}

const OWNER_PORTS: &str = "emacs_core/runtime/eval/parallel_exec/owner_ports.rs";
const BIND_ANCHOR: &str = "    fn bind(\n        &mut self,\n        target: super::parallel_exec::plain_reads::AdmittedBindTarget,";

/// The 28 bypass shapes of the step 5b review (its section 3), planted
/// against the seam as it is now: rules 1-2 against the private slab
/// halves, rule 3 against the crate-visible door `owner_detached_bind`
/// (the review's `detached_owner_bindings` is module-private now), rule 4
/// against the detached path.
const PROBES: [Probe; 28] = [
    Probe {
        rule: "1-2",
        name: "UFCS call of the unnoted write",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { fn probe_ufcs(&mut self) { OwnerSlab::replace_default_slot_unnoted(self, i, st); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "closure",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { fn probe_closure(&mut self) { let f = |s: &mut Self| s.replace_default_slot_unnoted(i, st); f(self); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "trait default method",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "trait ProbeWrite { fn probe(slab: &mut OwnerSlab) { slab.replace_default_slot_unnoted(i, st); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "function pointer",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { fn probe_ptr(&mut self) { let w: fn(&mut OwnerSlab, TlsIndex, SlotState) -> SlotState = OwnerSlab::replace_default_slot_unnoted; w(self, i, st); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "call in a macro in a macro",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { fn probe_nested(&mut self) { debug_assert!(matches!(self.replace_default_slot_unnoted(i, st), SlotState::NoBinding)); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "braced block in a macro",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { fn probe_braced(&mut self) { let _ = vec![{ self.replace_default_slot_unnoted(i, st) }]; } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "cfg(any(test, debug_assertions)) function",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "impl OwnerSlab { #[cfg(any(test, debug_assertions))] fn probe_cfg_any(&mut self) { self.replace_default_slot_unnoted(i, st); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "second `fn bind` in another impl",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "struct ProbeSeam<'a>(&'a mut OwnerSlab); impl ProbeSeam<'_> { fn bind(&mut self) { self.0.push_default_binding_detached(sym, i, c, v); } }",
            )
        },
    },
    Probe {
        rule: "1-2",
        name: "macro_rules!-generated method",
        plant: |s| {
            s.append(
                OWNER_BINDINGS,
                "macro_rules! probe_writer { () => { impl OwnerSlab { fn probe_gen(&mut self) { self.replace_default_slot_unnoted(i, st); } } }; }\nprobe_writer!();",
            )
        },
    },
    Probe {
        rule: "3",
        name: "direct call in another file",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "fn probe_direct(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "fully-qualified UFCS",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "fn probe_ufcs(ctx: &mut crate::emacs_core::eval::Context, t: AdmittedBindTarget, v: Value) -> bool { crate::emacs_core::eval::Context::owner_detached_bind(ctx, t, v) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "renamed type import",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "use crate::emacs_core::eval::Context as Ctx;\nfn probe_rename(ctx: &mut Ctx, t: AdmittedBindTarget, v: Value) -> bool { Ctx::owner_detached_bind(ctx, t, v) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "closure",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "fn probe_closure(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { let f = |c: &mut Context| c.owner_detached_bind(t, v); f(ctx) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "`fn bind` of the allowed impl in another file",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "impl OwnerPlainReads { fn bind(&mut self, ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) } }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "method path as a value",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "fn probe_value(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> Option<bool> { Some(ctx).map(|c| (Context::owner_detached_bind)(c, t, v)) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "call in a macro in a macro",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "fn probe_nested(ctx: &mut Context, t: AdmittedBindTarget, v: Value) { debug_assert!(matches!(ctx.owner_detached_bind(t, v), true)); }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "macro_rules!-generated function",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "macro_rules! probe_door { () => { fn probe_gen(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) } }; }\nprobe_door!();",
            )
        },
    },
    Probe {
        rule: "3",
        name: "cfg(any(test, feature = \"contract-fixtures\")) function",
        plant: |s| {
            s.append(
                OWNER_PORTS,
                "#[cfg(any(test, feature = \"contract-fixtures\"))] fn probe_cfg(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) }",
            )
        },
    },
    Probe {
        rule: "3",
        name: "production file through #[path] under tests/",
        plant: |s| {
            s.overlay.insert(
                "emacs_core/runtime/eval/parallel_exec/tests/probe_door.rs".to_owned(),
                "pub(crate) fn probe_path(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) }".to_owned(),
            );
            s.append(
                OWNER_PORTS,
                "#[path = \"tests/probe_door.rs\"] mod probe_door;",
            );
        },
    },
    Probe {
        rule: "3",
        name: "free `fn bind` in plain_reads.rs",
        plant: |s| {
            s.append(
                PLAIN_READS,
                "fn bind(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool { ctx.owner_detached_bind(t, v) }",
            )
        },
    },
    Probe {
        rule: "4",
        name: "`note_dropped` in the seam",
        plant: |s| s.plant_in_fn(OWNER_BINDINGS, BIND_ANCHOR, "note_dropped(None);"),
    },
    Probe {
        rule: "4",
        name: "fully-qualified `note_root_overwrite`",
        plant: |s| {
            s.plant_in_fn(
                OWNER_BINDINGS,
                BIND_ANCHOR,
                "neovm_value::tagged::gc::note_root_overwrite(value);",
            )
        },
    },
    Probe {
        rule: "4",
        name: "`try_specbind` in `owner_bind_resolved`",
        plant: |s| {
            s.plant_in_fn(
                PLAIN_READS,
                "pub(crate) fn owner_bind_resolved(",
                "let _ = ctx.try_specbind(sym, value);",
            )
        },
    },
    Probe {
        rule: "4",
        name: "forbidden call one helper below `bind`",
        plant: |s| {
            s.plant_in_fn(OWNER_BINDINGS, BIND_ANCHOR, "probe_helper(value);");
            s.append(
                OWNER_BINDINGS,
                "fn probe_helper(v: Value) { neovm_value::tagged::gc::note_root_overwrite(v); }",
            );
        },
    },
    Probe {
        rule: "4",
        name: "renamed import of `note_root_overwrite`",
        plant: |s| {
            s.plant_in_fn(OWNER_BINDINGS, BIND_ANCHOR, "review_nro(value);");
            s.append(
                OWNER_BINDINGS,
                "use neovm_value::tagged::gc::note_root_overwrite as review_nro;",
            );
        },
    },
    Probe {
        rule: "4",
        name: "braced block in a macro",
        plant: |s| {
            s.plant_in_fn(
                OWNER_BINDINGS,
                BIND_ANCHOR,
                "let _ = vec![{ note_dropped(None) }];",
            )
        },
    },
    Probe {
        rule: "4",
        name: "`try_specbind` through a function pointer",
        plant: |s| {
            s.plant_in_fn(
                PLAIN_READS,
                "pub(crate) fn owner_bind_resolved(",
                "let sb = crate::emacs_core::eval::Context::try_specbind; let _ = sb(ctx, sym, value);",
            )
        },
    },
    Probe {
        rule: "4",
        name: "forbidden call in a VM detached helper",
        plant: |s| {
            s.plant_in_fn(
                VM,
                "    fn owner_var_bind_detached(",
                "let _ = self.ctx.try_specbind(sym, value);",
            )
        },
    },
];

#[test]
fn the_seam_scan_rejects_every_planted_bypass() {
    let mut table = Vec::new();
    let mut missed = Vec::new();
    for (n, probe) in PROBES.iter().enumerate() {
        let mut sources = Sources::on_disk();
        (probe.plant)(&mut sources);
        let found = violations(&sources);
        let caught = !found.is_empty();
        table.push(format!(
            "{:>2} | rule {:<3} | {:<52} | {}",
            n + 1,
            probe.rule,
            probe.name,
            if caught {
                format!("CAUGHT: {}", found[0])
            } else {
                "MISSED".to_owned()
            }
        ));
        if !caught {
            missed.push(probe.name);
        }
    }
    eprintln!("{}", table.join("\n"));
    assert!(
        missed.is_empty(),
        "the guard missed planted bypasses: {missed:?}"
    );
}

#[test]
fn the_seam_scan_skips_only_test_gated_code() {
    // `#[cfg(test)]`, `#[cfg(all(test, ..))]` and `#[test]` items are not
    // production; the same plant without the gate is caught above.
    for gate in [
        "#[cfg(test)]",
        "#[cfg(all(test, feature = \"x\"))]",
        "#[test]",
    ] {
        let mut sources = Sources::on_disk();
        sources.append(
            OWNER_PORTS,
            &format!(
                "{gate} fn probe_test(ctx: &mut Context, t: AdmittedBindTarget, v: Value) -> bool {{ ctx.owner_detached_bind(t, v) }}"
            ),
        );
        assert_eq!(violations(&sources), Vec::<String>::new(), "{gate}");
    }
}
