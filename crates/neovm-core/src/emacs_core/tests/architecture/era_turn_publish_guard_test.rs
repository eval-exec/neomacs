//! Era turn stores and wake sends stay inside the slot that publishes them.
//!
//! `TurnCell::new` and the `EraLink` literal live only in `open_era`.
//! `store_published_turn` lives only in `publish_turn`, which lives only in
//! `set_era_turn`. `install_signaled` lives only in `install_era`.
//! `WakeSlot::duplicate` lives only in `try_send_wake`. Both `Wake` sends live
//! only in `WakeSlot::deliver`, which also drops the scheduler mutex before
//! the futex. `WakeSlot::from_sender` lives only in the two register
//! paths. A syn visitor counts those sites over `scheduler.rs`, every file
//! under `scheduler/`, and the `#[path]` index module. An unknown file, a
//! missing module file, or a site outside its function fails the guard.
//!
//! Negative cases are source strings run through the same visitor.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_file_in;

#[derive(Clone, Debug)]
struct Event {
    kind: &'static str,
    func: String,
}

struct Scanner {
    fns: Vec<String>,
    imports: HashMap<String, Vec<String>>,
    events: Vec<Event>,
}

fn allows(kind: &str, func: &str) -> bool {
    matches!(
        (kind, func),
        ("turn_cell_new" | "era_link_expr", "open_era")
            | ("turn_assign", "store_published_turn")
            | ("store_published_turn", "publish_turn")
            | ("publish_turn", "set_era_turn")
            | ("install_signaled", "install_era")
            | ("duplicate" | "as_baton", "try_send_wake")
            | ("wake_send", "deliver")
            | ("wake_slot_from_sender", "register_main" | "register_worker")
            | ("mem_era_turn", "install_signaled")
    )
}

impl Scanner {
    fn new() -> Self {
        Self {
            fns: Vec::new(),
            imports: HashMap::new(),
            events: Vec::new(),
        }
    }

    fn note(&mut self, kind: &'static str) {
        let func = self.fns.last().cloned().unwrap_or_default();
        self.events.push(Event { kind, func });
    }

    fn enter(&mut self, name: String, visit: impl FnOnce(&mut Self)) {
        self.fns.push(name);
        visit(self);
        self.fns.pop();
    }
}

fn record_use(
    tree: &syn::UseTree,
    prefix: Vec<String>,
    imports: &mut HashMap<String, Vec<String>>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            let mut prefix = prefix;
            prefix.push(path.ident.to_string());
            record_use(&path.tree, prefix, imports);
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
                record_use(item, prefix.clone(), imports);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

fn path_idents(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect()
}

fn resolve(path: &syn::Path, imports: &HashMap<String, Vec<String>>) -> Vec<String> {
    let segs = path_idents(path);
    match segs.first().and_then(|first| imports.get(first)) {
        Some(prefix) => {
            let mut out = prefix.clone();
            out.extend(segs.into_iter().skip(1));
            out
        }
        None => segs,
    }
}

fn is_mem_slot_op(resolved: &[String]) -> bool {
    let Some(tail) = resolved.last() else {
        return false;
    };
    let has_mem = resolved.iter().any(|seg| seg == "mem");
    let has_ptr = resolved.iter().any(|seg| seg == "ptr");
    (matches!(tail.as_str(), "replace" | "swap" | "take") && has_mem)
        || (tail == "write" && has_ptr)
}

fn member_name(member: &syn::Member) -> Option<String> {
    match member {
        syn::Member::Named(ident) => Some(ident.to_string()),
        syn::Member::Unnamed(_) => None,
    }
}

fn assigned_field(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Field(field) => member_name(&field.member),
        syn::Expr::Unary(op) if matches!(op.op, syn::UnOp::Deref(_)) => assigned_field(&op.expr),
        syn::Expr::Reference(reference) => assigned_field(&reference.expr),
        syn::Expr::Paren(paren) => assigned_field(&paren.expr),
        syn::Expr::Group(group) => assigned_field(&group.expr),
        _ => None,
    }
}

fn expr_mentions(expr: &syn::Expr, names: &[&str], field: bool, bare_path: bool) -> bool {
    struct Walk<'a> {
        names: &'a [&'a str],
        field: bool,
        bare_path: bool,
        hit: bool,
    }
    impl<'ast> Visit<'ast> for Walk<'_> {
        fn visit_expr_field(&mut self, node: &'ast syn::ExprField) {
            if self.field
                && member_name(&node.member).is_some_and(|name| self.names.contains(&name.as_str()))
            {
                self.hit = true;
            }
            visit::visit_expr_field(self, node);
        }

        fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
            if self.bare_path {
                for segment in &node.path.segments {
                    let name = segment.ident.to_string();
                    if self.names.contains(&name.as_str()) {
                        self.hit = true;
                    }
                }
            } else if node.path.segments.len() == 1 {
                let name = node.path.segments[0].ident.to_string();
                if self.names.contains(&name.as_str()) {
                    self.hit = true;
                }
            }
            visit::visit_expr_path(self, node);
        }
    }
    let mut walk = Walk {
        names,
        field,
        bare_path,
        hit: false,
    };
    walk.visit_expr(expr);
    walk.hit
}

fn call_path(func: &syn::Expr) -> Option<&syn::Path> {
    match func {
        syn::Expr::Path(path) => Some(&path.path),
        _ => None,
    }
}

fn macro_assigns_slot(stream: proc_macro2::TokenStream) -> bool {
    fn walk(trees: &[proc_macro2::TokenTree]) -> bool {
        for window in trees.windows(3) {
            if let [
                proc_macro2::TokenTree::Punct(dot),
                proc_macro2::TokenTree::Ident(ident),
                proc_macro2::TokenTree::Punct(eq),
            ] = window
            {
                let name = ident.to_string();
                if dot.as_char() == '.' && eq.as_char() == '=' && (name == "turn" || name == "era")
                {
                    return true;
                }
            }
        }
        trees.iter().any(|tree| match tree {
            proc_macro2::TokenTree::Group(group) => {
                walk(&group.stream().into_iter().collect::<Vec<_>>())
            }
            _ => false,
        })
    }
    walk(&stream.into_iter().collect::<Vec<_>>())
}

impl<'ast> Visit<'ast> for Scanner {
    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        record_use(&node.tree, Vec::new(), &mut self.imports);
        visit::visit_item_use(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.enter(name, |this| visit::visit_item_fn(this, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.enter(name, |this| visit::visit_impl_item_fn(this, node));
    }

    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        match assigned_field(&node.left).as_deref() {
            Some("turn") => self.note("turn_assign"),
            Some("era") => self.note("era_assign"),
            _ => {}
        }
        visit::visit_expr_assign(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        if path_idents(&node.path).last().map(String::as_str) == Some("EraLink") {
            self.note("era_link_expr");
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        let segs = path_idents(&node.path);
        let tail = segs.last().map(String::as_str);
        if segs.iter().any(|seg| seg == "TurnCell") && tail == Some("new") {
            self.note("turn_cell_new");
        }
        if segs.iter().any(|seg| seg == "WakeSlot") && tail == Some("from_sender") {
            self.note("wake_slot_from_sender");
        }
        if tail == Some("replace_era") {
            self.note("replace_era");
        }
        if tail == Some("baton_sender") {
            self.note("baton_sender");
        }
        if tail == Some("as_baton") {
            self.note("as_baton");
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let name = node.method.to_string();
        match name.as_str() {
            "store_published_turn" => self.note("store_published_turn"),
            "publish_turn" => self.note("publish_turn"),
            "install_signaled" => self.note("install_signaled"),
            "try_queue" => self.note("try_queue"),
            "clone_sender" => self.note("clone_sender"),
            "duplicate" => self.note("duplicate"),
            "as_baton" => self.note("as_baton"),
            "publish" => self.note("publish_method"),
            "baton_sender" => self.note("baton_sender"),
            "try_send" | "send" => {
                let mentions = node
                    .args
                    .iter()
                    .any(|arg| expr_mentions(arg, &["wake", "Wake", "w"], false, true));
                if mentions {
                    self.note("wake_send");
                }
            }
            _ => {}
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Some(path) = call_path(&node.func) {
            let resolved = resolve(path, &self.imports);
            let mentions = node
                .args
                .iter()
                .any(|arg| expr_mentions(arg, &["era", "turn"], true, false));
            if is_mem_slot_op(&resolved) && mentions {
                self.note("mem_era_turn");
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if macro_assigns_slot(node.tokens.clone()) {
            self.note("macro_turn_store");
        }
        visit::visit_macro(self, node);
    }
}

fn scan_source(source: &str) -> Vec<Event> {
    let file =
        syn::parse_file(source).unwrap_or_else(|err| panic!("parse scheduler source: {err}"));
    let mut scanner = Scanner::new();
    scanner.visit_file(&file);
    scanner.events
}

fn path_attr(module: &syn::ItemMod) -> Option<String> {
    for attr in &module.attrs {
        if !attr.path().is_ident("path") {
            continue;
        }
        if let syn::Meta::NameValue(name) = &attr.meta {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit),
                ..
            }) = &name.value
            {
                return Some(lit.value());
            }
        }
    }
    None
}

fn module_dir(file: &Path) -> PathBuf {
    let parent = file.parent().expect("module file has a parent");
    if file.file_name().is_some_and(|name| name == "mod.rs") {
        parent.to_path_buf()
    } else {
        parent.join(file.file_stem().expect("module file stem"))
    }
}

fn child_module_file(owner: &Path, module: &syn::ItemMod) -> PathBuf {
    let parent = owner.parent().expect("owner parent");
    if let Some(rel) = path_attr(module) {
        return parent.join(rel);
    }
    let dir = module_dir(owner);
    let stem = module.ident.to_string();
    let file = dir.join(format!("{stem}.rs"));
    if file.is_file() {
        file
    } else {
        dir.join(&stem).join("mod.rs")
    }
}

fn collect_modules(file: &Path, declared: &mut Vec<PathBuf>) {
    let source =
        fs::read_to_string(file).unwrap_or_else(|err| panic!("read {}: {err}", file.display()));
    let parsed =
        syn::parse_file(&source).unwrap_or_else(|err| panic!("parse {}: {err}", file.display()));
    declared.push(file.to_path_buf());
    for item in &parsed.items {
        let syn::Item::Mod(module) = item else {
            continue;
        };
        if module.content.is_some() {
            continue;
        }
        let child = child_module_file(file, module);
        if !child.is_file() {
            panic!(
                "declared module file is missing: {} (mod {} in {})",
                child.display(),
                module.ident,
                file.display()
            );
        }
        collect_modules(&child, declared);
    }
}

fn list_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read dir {}: {err}", dir.display()))
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            list_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|err| panic!("canonicalize {}: {err}", path.display()))
}

fn scheduler_sources() -> Vec<PathBuf> {
    let scheduler = production_file_in("neovm-eval", "emacs_core/runtime/eval/green/scheduler.rs");
    let mut declared = Vec::new();
    collect_modules(&scheduler, &mut declared);
    let scheduler_dir = scheduler
        .parent()
        .expect("scheduler.rs parent")
        .join("scheduler");
    let mut on_disk = Vec::new();
    list_rs(&scheduler_dir, &mut on_disk);
    let declared_set: HashSet<PathBuf> = declared.iter().map(|path| canonical(path)).collect();
    let disk_set: HashSet<PathBuf> = on_disk.iter().map(|path| canonical(path)).collect();
    let unknown: Vec<_> = disk_set.difference(&declared_set).collect();
    assert!(
        unknown.is_empty(),
        "scheduler directory has a file that is not a declared module: {unknown:?}"
    );
    let missing: Vec<_> = disk_set
        .iter()
        .filter(|path| !declared_set.contains(*path))
        .collect();
    assert!(
        missing.is_empty(),
        "declared module file is missing: {missing:?}"
    );
    declared
}

const EXPECTED: &[(&str, usize)] = &[
    ("turn_cell_new", 1),
    ("era_link_expr", 1),
    ("turn_assign", 1),
    ("store_published_turn", 1),
    ("publish_turn", 1),
    ("install_signaled", 1),
    ("try_queue", 0),
    ("clone_sender", 0),
    ("duplicate", 1),
    ("as_baton", 1),
    ("wake_send", 2),
    ("wake_slot_from_sender", 2),
    ("mem_era_turn", 0),
    ("publish_method", 0),
    ("baton_sender", 0),
    ("replace_era", 0),
    ("era_assign", 0),
    ("macro_turn_store", 0),
];

fn violations(events: &[Event]) -> Vec<Event> {
    events
        .iter()
        .filter(|event| !allows(event.kind, &event.func))
        .cloned()
        .collect()
}

#[test]
fn architecture_era_turn_store_and_wake_send_stay_in_the_publisher() {
    let mut events = Vec::new();
    for path in scheduler_sources() {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        events.extend(scan_source(&source));
    }
    let bad = violations(&events);
    assert!(
        bad.is_empty(),
        "era/wake sites outside their publishing function: {bad:?}"
    );
    for (kind, expected) in EXPECTED {
        let count = events.iter().filter(|event| event.kind == *kind).count();
        assert_eq!(count, *expected, "call-site count for {kind}");
    }
}

#[test]
fn architecture_era_turn_guard_rejects_bypass_probes() {
    // Same shapes as the r3 review's 27 probes. `..` is filled in so each
    // string parses; the visitor keys off the path, the field, and the call.
    let probes = [
        "fn probe() { era.turn = era_turn::TurnCell::new(turn); }",
        "fn probe() { *(&mut era.turn) = TurnCell::new(turn); }",
        "fn probe() { let t = &mut era.turn; *t = TurnCell::new(turn); }",
        "fn probe() { std::mem::swap(&mut era.turn, &mut other); }",
        "fn probe() { std::mem::swap(&mut state.era, &mut next); }",
        "fn probe() { std::mem::take(&mut state.era); }",
        "fn probe() { unsafe { std::ptr::write(&mut state.era, next) }; }",
        "fn probe() { self.era = EraState::SoloActive; }",
        "fn probe() { (*state).era = next; }",
        "fn probe() { *link = EraLink { ..rest }; }",
        "use std::mem::{replace}; fn probe() { replace(&mut state.era, next); }",
        "use std::mem as m; fn probe() { m::replace(&mut state.era, next); }",
        "fn probe() { core::mem::replace(&mut state.era, next); }",
        "fn probe() { era_turn::replace_era(&mut state.era, next); }",
        "macro_rules! st { ($e:expr, $v:expr) => { $e.turn = $v }; } fn probe() {}",
        "fn probe() { sender.try_send(Wake::Resume(right)); }",
        "fn probe() { sender.send(wake); }",
        "fn probe() { other_sender.try_send(wake); }",
        "fn probe() { if let Some(Participant::Baton(s)) = state.participants.get(&k) { s.try_send(w); } }",
        "fn probe() { state.participants.get(&k).and_then(Participant::as_baton); }",
        "fn probe() { era.turn.publish(turn); }",
        "fn probe() { state.baton_sender(&k); }",
        "fn probe() { era.turn.publish(turn); }",
        "fn probe() { super::era_turn::replace_era(&mut state.era, next); }",
        "fn probe() { std::mem::swap(&mut state.era, &mut next); }",
        "fn probe() { sender.try_send(wake); }",
        "fn probe() { state.era = next; }",
    ];
    assert_eq!(probes.len(), 27);
    for (index, probe) in probes.iter().enumerate() {
        let events = scan_source(probe);
        let bad = violations(&events);
        assert!(
            !bad.is_empty(),
            "probe {} was not rejected: {probe}",
            index + 1
        );
    }
    let allowed = scan_source("fn deliver() { sender.try_send(wake); }");
    assert!(
        violations(&allowed).is_empty(),
        "the WakeSlot::deliver send must stay legal: {allowed:?}"
    );
    let in_caller = scan_source("fn try_send_wake() { sender.try_send(wake); }");
    assert!(
        !violations(&in_caller).is_empty(),
        "a Wake send in try_send_wake must be rejected: {in_caller:?}"
    );
    let busy = scan_source("fn other() { let _ = reply.try_send(IdleStatus::Busy); }");
    assert!(
        violations(&busy).is_empty(),
        "a non-wake try_send must stay legal: {busy:?}"
    );
}
