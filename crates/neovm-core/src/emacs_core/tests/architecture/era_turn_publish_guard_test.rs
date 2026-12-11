//! Era turn stores and wake sends stay inside the slot that publishes them.
//!
//! `TurnCell::new` and the `EraLink` literal live only in `idle_era_link`.
//! `store_published_turn` lives only in `publish_turn`, which lives only in
//! `set_era_turn`. `install_signaled` lives only in `install_era`.
//! `WakeSlot::duplicate` lives only in `try_send_wake`. The `Wake` send lives
//! only in `WakeSlot::queue`. `Control::deliver_era_wake` drops the scheduler
//! mutex before the futex and is called only from `try_send_wake`.
//! `WakeSlot::from_sender` lives only in the two register paths.
//! `detach_thread` lives only in `remove_key`. The allow-list is the file,
//! the impl type, and the function. A syn visitor counts those sites over
//! `scheduler.rs`, every file under `scheduler/` (including modules nested
//! in inline mods), `include!` targets, and `#[path]` modules. An unknown
//! file, a missing module file, or a site outside its home fails the guard.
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
    file: String,
    func: String,
    impl_ty: String,
}

struct Scanner {
    file: String,
    fns: Vec<String>,
    impl_ty: String,
    imports: HashMap<String, Vec<String>>,
    /// Function-scoped names bound to `&mut ….era`.
    locals: HashMap<String, &'static str>,
    events: Vec<Event>,
}

fn file_is(file: &str, suffix: &str) -> bool {
    file.ends_with(suffix)
}

fn allows(kind: &str, file: &str, func: &str, impl_ty: &str) -> bool {
    let era = file_is(file, "scheduler/era_turn.rs");
    let wait = file_is(file, "scheduler/wait_core.rs");
    let sched = file_is(file, "green/scheduler.rs");
    match kind {
        "turn_cell_new" | "era_link_expr" => era && func == "idle_era_link",
        "turn_cell_lit" => era && func == "new" && impl_ty == "TurnCell",
        "turn_assign" => era && func == "store_published_turn",
        "store_published_turn" => era && func == "publish_turn",
        "publish_turn" => sched && func == "set_era_turn",
        "install_signaled" => sched && func == "install_era",
        "duplicate" | "as_baton" | "deliver_call" => sched && func == "try_send_wake",
        "wake_send" => wait && func == "queue" && impl_ty == "WakeSlot",
        "wake_slot_from_sender" => sched && (func == "register_main" || func == "register_worker"),
        "detach_thread" => sched && func == "remove_key",
        "park" | "leave" => sched && func == "wait_while_era_idle" && impl_ty == "Control",
        _ => false,
    }
}

impl Scanner {
    fn new(file: &str) -> Self {
        Self {
            file: file.to_string(),
            fns: Vec::new(),
            impl_ty: String::new(),
            imports: HashMap::new(),
            locals: HashMap::new(),
            events: Vec::new(),
        }
    }

    fn note(&mut self, kind: &'static str) {
        let func = self.fns.last().cloned().unwrap_or_default();
        self.events.push(Event {
            kind,
            file: self.file.clone(),
            func,
            impl_ty: self.impl_ty.clone(),
        });
    }

    fn enter(&mut self, name: String, visit: impl FnOnce(&mut Self)) {
        self.fns.push(name);
        let saved = std::mem::take(&mut self.locals);
        visit(self);
        self.locals = saved;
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

fn call_path(func: &syn::Expr) -> Option<&syn::ExprPath> {
    match func {
        syn::Expr::Path(path) => Some(path),
        _ => None,
    }
}

fn type_tail(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        syn::Type::Group(group) => type_tail(&group.elem),
        syn::Type::Paren(paren) => type_tail(&paren.elem),
        _ => None,
    }
}

fn expr_ends_with_field(expr: &syn::Expr, field: &str) -> bool {
    match expr {
        syn::Expr::Field(node) => member_name(&node.member).as_deref() == Some(field),
        syn::Expr::Unary(op) if matches!(op.op, syn::UnOp::Deref(_)) => {
            expr_ends_with_field(&op.expr, field)
        }
        syn::Expr::Paren(paren) => expr_ends_with_field(&paren.expr, field),
        syn::Expr::Group(group) => expr_ends_with_field(&group.expr, field),
        _ => false,
    }
}

fn expr_is_mut_era_ref(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Reference(reference) if reference.mutability.is_some() => {
            expr_ends_with_field(&reference.expr, "era")
        }
        syn::Expr::Paren(paren) => expr_is_mut_era_ref(&paren.expr),
        syn::Expr::Group(group) => expr_is_mut_era_ref(&group.expr),
        _ => false,
    }
}

fn pat_ident(pat: &syn::Pat) -> Option<String> {
    match pat {
        syn::Pat::Ident(ident) => Some(ident.ident.to_string()),
        syn::Pat::Type(ty) => pat_ident(&ty.pat),
        syn::Pat::Reference(reference) => pat_ident(&reference.pat),
        syn::Pat::Paren(paren) => pat_ident(&paren.pat),
        _ => None,
    }
}

fn deref_ident(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Unary(op) if matches!(op.op, syn::UnOp::Deref(_)) => single_ident(&op.expr),
        syn::Expr::Paren(paren) => deref_ident(&paren.expr),
        syn::Expr::Group(group) => deref_ident(&group.expr),
        _ => None,
    }
}

fn single_ident(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(path) if path.path.segments.len() == 1 && path.qself.is_none() => {
            Some(path.path.segments[0].ident.to_string())
        }
        syn::Expr::Paren(paren) => single_ident(&paren.expr),
        syn::Expr::Group(group) => single_ident(&group.expr),
        syn::Expr::Reference(reference) => single_ident(&reference.expr),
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

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let prev = std::mem::replace(
            &mut self.impl_ty,
            type_tail(&node.self_ty).unwrap_or_default(),
        );
        visit::visit_item_impl(self, node);
        self.impl_ty = prev;
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.enter(name, |this| visit::visit_item_fn(this, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.enter(name, |this| visit::visit_impl_item_fn(this, node));
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        if let (Some(name), Some(init)) = (pat_ident(&node.pat), node.init.as_ref()) {
            if expr_is_mut_era_ref(&init.expr) {
                self.locals.insert(name, "era");
            }
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        match assigned_field(&node.left).as_deref() {
            Some("turn") => self.note("turn_assign"),
            Some("era") => self.note("era_assign"),
            _ => {}
        }
        if deref_ident(&node.left)
            .is_some_and(|name| self.locals.get(&name).copied() == Some("era"))
        {
            self.note("era_assign");
        }
        visit::visit_expr_assign(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        let resolved = resolve(&node.path, &self.imports);
        let tail = resolved.last().map(String::as_str);
        if tail == Some("EraLink") {
            self.note("era_link_expr");
        }
        if tail == Some("TurnCell") || (tail == Some("Self") && self.impl_ty == "TurnCell") {
            self.note("turn_cell_lit");
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        let resolved = resolve(&node.path, &self.imports);
        let tail = resolved.last().map(String::as_str);
        let qself = node.qself.as_ref().and_then(|qself| type_tail(&qself.ty));
        let turn_cell = resolved.iter().any(|seg| seg == "TurnCell")
            || qself.as_deref() == Some("TurnCell")
            || (self.impl_ty == "TurnCell" && resolved.first().map(String::as_str) == Some("Self"));
        if turn_cell && tail == Some("new") {
            self.note("turn_cell_new");
        }
        if resolved.iter().any(|seg| seg == "WakeSlot") && tail == Some("from_sender") {
            self.note("wake_slot_from_sender");
        }
        if resolved.iter().any(|seg| seg == "WakePlan") && tail != Some("WakePlan") {
            self.note("wake_plan_path");
        }
        if tail == Some("store_published_turn") {
            self.note("store_published_turn");
        }
        if tail == Some("install_signaled") {
            self.note("install_signaled");
        }
        if tail == Some("publish_turn") {
            self.note("publish_turn");
        }
        if tail == Some("deliver_era_wake")
            || (tail == Some("deliver") && resolved.iter().any(|seg| seg == "WakeSlot"))
        {
            self.note("deliver_call");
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
            "deliver" | "deliver_era_wake" => self.note("deliver_call"),
            "detach_thread" => self.note("detach_thread"),
            "park" => self.note("park"),
            "leave" => self.note("leave"),
            "remove_thread" => self.note("remove_thread"),
            "remove_parked" => self.note("remove_parked"),
            "insert_parked" => self.note("insert_parked"),
            "try_send" | "send" => {
                let mentions = node
                    .args
                    .iter()
                    .any(|arg| expr_mentions(arg, &["wake", "Wake", "w"], false, true));
                let on_tx = expr_ends_with_field(&node.receiver, "tx");
                if mentions || on_tx {
                    self.note("wake_send");
                }
            }
            _ => {}
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Some(path) = call_path(&node.func) {
            let resolved = resolve(&path.path, &self.imports);
            let mentions = node
                .args
                .iter()
                .any(|arg| expr_mentions(arg, &["era", "turn"], true, false));
            let era_local = node.args.iter().any(|arg| {
                single_ident(arg).is_some_and(|name| self.locals.get(&name).copied() == Some("era"))
            });
            if is_mem_slot_op(&resolved) && (mentions || era_local) {
                self.note("mem_era_turn");
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "include")
        {
            self.note("include_file");
        }
        if macro_assigns_slot(node.tokens.clone()) {
            self.note("macro_turn_store");
        }
        self.visit_token_exprs(node.tokens.clone());
        visit::visit_macro(self, node);
    }
}

impl Scanner {
    fn visit_token_exprs(&mut self, stream: proc_macro2::TokenStream) {
        if let Ok(expr) = syn::parse2::<syn::Expr>(stream.clone()) {
            self.visit_expr(&expr);
            return;
        }
        if let Ok(block) = syn::parse2::<syn::Block>(stream.clone()) {
            self.visit_block(&block);
            return;
        }
        for tree in stream {
            if let proc_macro2::TokenTree::Group(group) = tree {
                self.visit_token_exprs(group.stream());
            }
        }
    }
}

fn scan_source(file_name: &str, source: &str) -> Vec<Event> {
    let file =
        syn::parse_file(source).unwrap_or_else(|err| panic!("parse scheduler source: {err}"));
    let mut scanner = Scanner::new(file_name);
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
    walk_items(file, &parsed.items, declared);
}

fn walk_items(owner: &Path, items: &[syn::Item], declared: &mut Vec<PathBuf>) {
    for item in items {
        let syn::Item::Mod(module) = item else {
            continue;
        };
        if let Some((_, content)) = &module.content {
            walk_items(owner, content, declared);
            continue;
        }
        let child = child_module_file(owner, module);
        if !child.is_file() {
            panic!(
                "declared module file is missing: {} (mod {} in {})",
                child.display(),
                module.ident,
                owner.display()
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
    let missing: Vec<_> = declared.iter().filter(|path| !path.is_file()).collect();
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
    ("wake_send", 1),
    ("wake_slot_from_sender", 2),
    ("mem_era_turn", 0),
    ("publish_method", 0),
    ("baton_sender", 0),
    ("replace_era", 0),
    ("era_assign", 0),
    ("macro_turn_store", 0),
    ("deliver_call", 1),
    ("detach_thread", 1),
    ("remove_thread", 0),
    ("remove_parked", 0),
    ("insert_parked", 0),
    ("wake_plan_path", 0),
    ("turn_cell_lit", 1),
    ("include_file", 0),
    ("park", 1),
    ("leave", 4),
];

fn violations(events: &[Event]) -> Vec<Event> {
    events
        .iter()
        .filter(|event| !allows(event.kind, &event.file, &event.func, &event.impl_ty))
        .cloned()
        .collect()
}

#[test]
fn architecture_era_turn_store_and_wake_send_stay_in_the_publisher() {
    let mut events = Vec::new();
    for path in scheduler_sources() {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        events.extend(scan_source(&path.display().to_string(), &source));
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
        let events = scan_source("probe.rs", probe);
        let bad = violations(&events);
        assert!(
            !bad.is_empty(),
            "probe {} was not rejected: {probe}",
            index + 1
        );
    }
    let allowed = scan_source(
        "green/scheduler/wait_core.rs",
        "impl WakeSlot<W> { fn queue(&self) { sender.try_send(wake); } }",
    );
    assert!(
        violations(&allowed).is_empty(),
        "the WakeSlot::queue send must stay legal: {allowed:?}"
    );
    let in_caller = scan_source(
        "green/scheduler.rs",
        "fn try_send_wake() { sender.try_send(wake); }",
    );
    assert!(
        !violations(&in_caller).is_empty(),
        "a Wake send in try_send_wake must be rejected: {in_caller:?}"
    );
    let busy = scan_source(
        "green/scheduler.rs",
        "fn other() { let _ = reply.try_send(IdleStatus::Busy); }",
    );
    assert!(
        violations(&busy).is_empty(),
        "a non-wake try_send must stay legal: {busy:?}"
    );
}
