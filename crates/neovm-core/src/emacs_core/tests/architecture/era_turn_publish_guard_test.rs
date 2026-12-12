//! Era turn stores and wake sends stay inside the slot that publishes them.
//!
//! `TurnCell::new` and the `EraLink` literal live only in `idle_era_link`.
//! `store_published_turn` lives only in `publish_turn`, which lives only in
//! `set_era_turn`. `install_signaled` lives only in `install_era`.
//! `WakeSlot::duplicate` lives only in `try_send_wake`. The `Wake` send lives
//! only in `WakeSlot::queue`. Calls to `queue` live only in
//! `Control::deliver_era_wake`, which drops the scheduler mutex before the
//! futex and is called only from `try_send_wake`. `WakeSlot::from_sender`
//! lives only in the two register paths. `detach_thread` lives only in
//! `remove_key`. `park` and `leave` live only in `wait_while_era_idle`.
//! `insert_signal` and the era-receiver map insert live only in the two
//! register paths, plus the receiver's `Drop`. The allow-list is the file,
//! the impl type, and the function. A trait impl is not the inherent impl of
//! the same type. A syn visitor counts those sites over `scheduler.rs`, every
//! file under `scheduler/` (including modules nested in inline mods), and
//! `#[path]` modules. The guard rejects every `include!`. An unknown file,
//! a missing module file, or a site outside its home fails the guard.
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
    /// Function-scoped names bound to a mut era slot or to the whole state.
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
        "turn_cell_new" | "era_link_expr" => era && func == "idle_era_link" && impl_ty.is_empty(),
        "turn_cell_lit" => era && func == "new" && impl_ty == "TurnCell",
        "turn_assign" => era && func == "store_published_turn" && impl_ty == "TurnCell",
        "store_published_turn" => era && func == "publish_turn" && impl_ty == "EraSlot",
        "publish_turn" => sched && func == "set_era_turn" && impl_ty == "ControlState",
        "install_signaled" => sched && func == "install_era" && impl_ty == "ControlState",
        "duplicate" | "as_baton" | "deliver_call" => {
            sched && func == "try_send_wake" && impl_ty == "Control"
        }
        "wake_send" => wait && func == "queue" && impl_ty == "WakeSlot",
        "wake_slot_from_sender" => {
            sched && impl_ty == "Control" && (func == "register_main" || func == "register_worker")
        }
        "detach_thread" => sched && func == "remove_key" && impl_ty == "Control",
        "park" | "leave" => sched && func == "wait_while_era_idle" && impl_ty == "Control",
        "queue_call" => sched && func == "deliver_era_wake" && impl_ty == "Control",
        "insert_signal" => {
            sched && impl_ty == "Control" && (func == "register_main" || func == "register_worker")
        }
        "signal_rx_insert" => {
            (sched
                && impl_ty == "Control"
                && (func == "register_main" || func == "register_worker"))
                || (era && func == "drop" && impl_ty == "trait:EraSignalRx")
        }
        "idle_era_link_call" => sched && func == "open_era" && impl_ty == "Control",
        "authority_check" => {
            (era && func == "wake_plan" && impl_ty == "EraSlot")
                || (sched && func == "check_turn_authority" && impl_ty == "Control")
        }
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
        || (matches!(tail.as_str(), "write" | "swap" | "replace" | "read") && has_ptr)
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

fn expr_contains_mut_era_ref(expr: &syn::Expr) -> bool {
    struct Walk {
        hit: bool,
    }
    impl Visit<'_> for Walk {
        fn visit_expr(&mut self, node: &syn::Expr) {
            if expr_is_mut_era_ref(node) {
                self.hit = true;
            }
            visit::visit_expr(self, node);
        }
    }
    let mut walk = Walk { hit: false };
    walk.visit_expr(expr);
    walk.hit
}

fn peel_group(expr: &syn::Expr) -> &syn::Expr {
    match expr {
        syn::Expr::Paren(paren) => peel_group(&paren.expr),
        syn::Expr::Group(group) => peel_group(&group.expr),
        other => other,
    }
}

fn expr_is_state_call(expr: &syn::Expr) -> bool {
    matches!(peel_group(expr), syn::Expr::MethodCall(call) if call.method == "state")
}

fn expr_is_path_call_named(expr: &syn::Expr, name: &str) -> bool {
    let syn::Expr::Call(call) = peel_group(expr) else {
        return false;
    };
    call_path(&call.func).is_some_and(|path| {
        path.path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name)
    })
}

/// A `.state()` method or a path call whose tail is `state`, such as
/// `Control::state(self)`.
fn expr_is_state_producer(expr: &syn::Expr) -> bool {
    expr_is_state_call(expr) || expr_is_path_call_named(expr, "state")
}

fn expr_is_deref_of_state_call(expr: &syn::Expr) -> bool {
    match peel_group(expr) {
        syn::Expr::Unary(op) if matches!(op.op, syn::UnOp::Deref(_)) => {
            expr_is_state_producer(&op.expr)
        }
        _ => false,
    }
}

fn ident_is_state(expr: &syn::Expr, locals: &HashMap<String, &'static str>) -> bool {
    single_ident(expr)
        .is_some_and(|name| name == "state" || locals.get(&name).copied() == Some("state"))
}

fn place_is_whole_state(expr: &syn::Expr, locals: &HashMap<String, &'static str>) -> bool {
    match expr {
        syn::Expr::Unary(op) if matches!(op.op, syn::UnOp::Deref(_)) => {
            ident_is_state(&op.expr, locals) || expr_is_state_producer(&op.expr)
        }
        syn::Expr::Paren(paren) => place_is_whole_state(&paren.expr, locals),
        syn::Expr::Group(group) => place_is_whole_state(&group.expr, locals),
        other => ident_is_state(other, locals),
    }
}

fn expr_is_whole_state_mut(expr: &syn::Expr, locals: &HashMap<String, &'static str>) -> bool {
    match expr {
        syn::Expr::Reference(reference) if reference.mutability.is_some() => {
            place_is_whole_state(&reference.expr, locals)
        }
        syn::Expr::Paren(paren) => expr_is_whole_state_mut(&paren.expr, locals),
        syn::Expr::Group(group) => expr_is_whole_state_mut(&group.expr, locals),
        other => ident_is_state(other, locals),
    }
}

fn nested_idents(pat: &syn::Pat, out: &mut Vec<String>) {
    match pat {
        syn::Pat::Ident(ident) => out.push(ident.ident.to_string()),
        syn::Pat::Type(ty) => nested_idents(&ty.pat, out),
        syn::Pat::Reference(reference) => nested_idents(&reference.pat, out),
        syn::Pat::Paren(paren) => nested_idents(&paren.pat, out),
        syn::Pat::Tuple(tuple) => {
            for elem in &tuple.elems {
                nested_idents(elem, out);
            }
        }
        syn::Pat::TupleStruct(tuple) => {
            for elem in &tuple.elems {
                nested_idents(elem, out);
            }
        }
        syn::Pat::Struct(pat) => {
            for field in &pat.fields {
                nested_idents(&field.pat, out);
            }
        }
        syn::Pat::Slice(slice) => {
            for elem in &slice.elems {
                nested_idents(elem, out);
            }
        }
        _ => {}
    }
}

fn pat_mentions_type(pat: &syn::Pat, name: &str) -> bool {
    match pat {
        syn::Pat::Type(ty) => type_mentions(&ty.ty, name),
        syn::Pat::Reference(reference) => pat_mentions_type(&reference.pat, name),
        syn::Pat::Paren(paren) => pat_mentions_type(&paren.pat, name),
        _ => false,
    }
}

fn type_mentions(ty: &syn::Type, name: &str) -> bool {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .iter()
            .any(|segment| segment.ident == name),
        syn::Type::Reference(reference) => type_mentions(&reference.elem, name),
        syn::Type::Group(group) => type_mentions(&group.elem, name),
        syn::Type::Paren(paren) => type_mentions(&paren.elem, name),
        syn::Type::Tuple(tuple) => tuple.elems.iter().any(|elem| type_mentions(elem, name)),
        _ => false,
    }
}

fn bind_pat(pat: &syn::Pat, init: &syn::Expr, locals: &mut HashMap<String, &'static str>) {
    if expr_contains_mut_era_ref(init) {
        let mut names = Vec::new();
        nested_idents(pat, &mut names);
        for name in names {
            locals.insert(name, "era");
        }
    }
    if let syn::Pat::Struct(structure) = pat {
        let tail = structure
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string());
        if tail.as_deref() == Some("ControlState") && expr_is_whole_state_mut(init, locals) {
            for field in &structure.fields {
                if member_name(&field.member).as_deref() == Some("era")
                    && let Some(name) = pat_ident(&field.pat)
                {
                    locals.insert(name, "era");
                }
            }
        }
    }
    if expr_is_whole_state_mut(init, locals)
        && let Some(name) = pat_ident(pat)
        && !expr_contains_mut_era_ref(init)
    {
        locals.insert(name, "state");
    }
    if expr_is_state_call(init)
        && let Some(name) = pat_ident(pat)
    {
        locals.insert(name, "state");
    }
    if let Some(name) = pat_ident(pat) {
        if pat_mentions_type(pat, "EraSlot") {
            locals.insert(name.clone(), "era");
        }
        if pat_mentions_type(pat, "ControlState") {
            locals.insert(name, "state");
        }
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
        // syn's `ItemImpl::trait_` is `(Path, For)`. The `!` of a negative
        // impl is no longer a third element.
        if let Some((trait_path, _)) = &node.trait_ {
            let tail = trait_path
                .segments
                .last()
                .map(|segment| segment.ident.to_string());
            if matches!(
                tail.as_deref(),
                Some("Sealed" | "HeldSchedulerLock" | "WakePlanView" | "RelockSignal")
            ) {
                self.note("seal_impl");
            }
        }
        let self_ty = type_tail(&node.self_ty).unwrap_or_default();
        // A trait impl is not the inherent home of the same self type.
        let recorded = if node.trait_.is_some() {
            format!("trait:{self_ty}")
        } else {
            self_ty
        };
        let prev = std::mem::replace(&mut self.impl_ty, recorded);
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
        if let Some(init) = node.init.as_ref() {
            bind_pat(&node.pat, &init.expr, &mut self.locals);
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_let(&mut self, node: &'ast syn::ExprLet) {
        bind_pat(&node.pat, &node.expr, &mut self.locals);
        visit::visit_expr_let(self, node);
    }

    fn visit_expr_closure(&mut self, node: &'ast syn::ExprClosure) {
        for input in &node.inputs {
            if let Some(name) = pat_ident(input) {
                if pat_mentions_type(input, "EraSlot") {
                    self.locals.insert(name.clone(), "era");
                }
                if pat_mentions_type(input, "ControlState") {
                    self.locals.insert(name, "state");
                }
            }
        }
        visit::visit_expr_closure(self, node);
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
        if deref_ident(&node.left)
            .is_some_and(|name| name == "state" || self.locals.get(&name).copied() == Some("state"))
        {
            self.note("state_assign");
        }
        if expr_is_deref_of_state_call(&node.left) {
            self.note("state_assign");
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
        if tail == Some("detach_thread") {
            self.note("detach_thread");
        }
        if tail == Some("duplicate") {
            self.note("duplicate");
        }
        if tail == Some("idle_era_link") {
            self.note("idle_era_link_call");
        }
        if tail == Some("check_authority") {
            self.note("authority_check");
        }
        match tail {
            Some("park") => self.note("park"),
            Some("leave") => self.note("leave"),
            Some("insert_signal") => self.note("insert_signal"),
            Some("queue") => self.note("queue_call"),
            _ => {}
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
            "insert_signal" => self.note("insert_signal"),
            "queue" => self.note("queue_call"),
            "insert" => {
                if expr_mentions(&node.receiver, &["era_signal_rx"], true, false) {
                    self.note("signal_rx_insert");
                }
            }
            "check_authority" => self.note("authority_check"),
            "remove_thread" => self.note("remove_thread"),
            "remove_parked" => self.note("remove_parked"),
            "insert_parked" => self.note("insert_parked"),
            "try_send" | "send" => {
                let mentions = node
                    .args
                    .iter()
                    .any(|arg| expr_mentions(arg, &["wake", "Wake", "w"], false, true));
                let on_tx = expr_ends_with_field(&node.receiver, "tx");
                let in_wait = file_is(&self.file, "scheduler/wait_core.rs");
                if mentions || on_tx || in_wait {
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
            let whole_state = node
                .args
                .iter()
                .any(|arg| expr_is_whole_state_mut(arg, &self.locals));
            if is_mem_slot_op(&resolved) && whole_state {
                self.note("state_assign");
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
        self.note_unparsed_method_calls(node.tokens.clone());
        self.visit_token_exprs(node.tokens.clone());
        visit::visit_macro(self, node);
    }
}

impl Scanner {
    /// A `macro_rules` body that does not parse still counts the method names
    /// [`Visit::visit_expr_method_call`] counts, in `.name(` and `::name`
    /// form, plus `era_signal_rx` followed by `.insert(`. The call
    /// parenthesis is a token group. A body that parses is visited as an
    /// expression, so this walk skips it and does not double-count.
    /// `saw_rx` stays set across groups so the receiver name and the insert
    /// can sit in different token groups.
    fn note_unparsed_method_calls(&mut self, stream: proc_macro2::TokenStream) {
        if syn::parse2::<syn::Expr>(stream.clone()).is_ok()
            || syn::parse2::<syn::Block>(stream.clone()).is_ok()
        {
            return;
        }
        let trees: Vec<proc_macro2::TokenTree> = stream.into_iter().collect();
        self.walk_unparsed_method_calls(&trees, &mut false);
    }

    fn walk_unparsed_method_calls(&mut self, trees: &[proc_macro2::TokenTree], saw_rx: &mut bool) {
        let mut index = 0;
        while index < trees.len() {
            if let proc_macro2::TokenTree::Ident(ident) = &trees[index]
                && ident.to_string() == "era_signal_rx"
            {
                *saw_rx = true;
            }
            if index + 2 < trees.len() {
                if let (proc_macro2::TokenTree::Punct(dot), proc_macro2::TokenTree::Ident(ident)) =
                    (&trees[index], &trees[index + 1])
                {
                    let call = match &trees[index + 2] {
                        proc_macro2::TokenTree::Punct(paren) => paren.as_char() == '(',
                        proc_macro2::TokenTree::Group(group) => {
                            group.delimiter() == proc_macro2::Delimiter::Parenthesis
                        }
                        _ => false,
                    };
                    if dot.as_char() == '.' && call {
                        self.note_counted_method(&ident.to_string(), *saw_rx);
                    }
                }
                if let (
                    proc_macro2::TokenTree::Punct(first),
                    proc_macro2::TokenTree::Punct(second),
                    proc_macro2::TokenTree::Ident(ident),
                ) = (&trees[index], &trees[index + 1], &trees[index + 2])
                {
                    if first.as_char() == ':'
                        && second.as_char() == ':'
                        && first.spacing() == proc_macro2::Spacing::Joint
                    {
                        self.note_counted_method(&ident.to_string(), *saw_rx);
                    }
                }
            }
            if let proc_macro2::TokenTree::Group(group) = &trees[index] {
                let nested = group.stream();
                let parsed = syn::parse2::<syn::Expr>(nested.clone()).is_ok()
                    || syn::parse2::<syn::Block>(nested.clone()).is_ok();
                if !parsed {
                    let nested_trees: Vec<proc_macro2::TokenTree> = nested.into_iter().collect();
                    self.walk_unparsed_method_calls(&nested_trees, saw_rx);
                }
            }
            index += 1;
        }
    }

    /// Method names [`Visit::visit_expr_method_call`] counts, plus the path
    /// tails that visitor's path arm counts under the same names. `insert`
    /// counts only after the walk has seen `era_signal_rx`.
    fn note_counted_method(&mut self, name: &str, saw_rx: bool) {
        match name {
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
            "insert_signal" => self.note("insert_signal"),
            "queue" => self.note("queue_call"),
            "insert" if saw_rx => self.note("signal_rx_insert"),
            "check_authority" => self.note("authority_check"),
            "remove_thread" => self.note("remove_thread"),
            "remove_parked" => self.note("remove_parked"),
            "insert_parked" => self.note("insert_parked"),
            "idle_era_link" => self.note("idle_era_link_call"),
            "replace_era" => self.note("replace_era"),
            _ => {}
        }
    }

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
    declared.push(file.to_path_buf());
    if !file.is_file() {
        return;
    }
    let source =
        fs::read_to_string(file).unwrap_or_else(|err| panic!("read {}: {err}", file.display()));
    let parsed =
        syn::parse_file(&source).unwrap_or_else(|err| panic!("parse {}: {err}", file.display()));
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
            declared.push(child);
            continue;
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
    let missing: Vec<_> = declared.iter().filter(|path| !path.is_file()).collect();
    assert!(
        missing.is_empty(),
        "declared module file is missing: {missing:?}"
    );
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
    ("queue_call", 2),
    ("insert_signal", 2),
    ("signal_rx_insert", 3),
    ("idle_era_link_call", 1),
    ("authority_check", 2),
    ("state_assign", 0),
    ("seal_impl", 0),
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
    // The first 27 are the r3 probes. The rest are the r7 bypasses, then the
    // r9 holes: unparsed `queue` / `insert_signal` / receiver-map `insert`,
    // and the `.state()` forms that are not a bare identifier. `..` is filled
    // in so each string parses; the visitor keys off the path, the field, and
    // the call.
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
        "fn probe() { *state = ControlState::default(); }",
        "fn probe() { unsafe { std::ptr::swap(&mut state.era, &mut other) }; }",
        "fn probe() { let old = unsafe { std::ptr::replace(&mut state.era, era_turn::EraSlot::default()) }; }",
        "fn probe() { let seat = state.era.park(target); state.era.leave(seat, &dummy_rx); }",
        "impl EraReceiverDrop { fn try_send_wake(&self) { self.control.deliver_era_wake(slot, wake, state, target); } }",
        "impl EraSignalRx { fn wait_while_era_idle(&self) { state.era.leave(seat, self); } }",
        "impl ControlState { fn wait_while_era_idle(&mut self) { self.era.park(me); } }",
        "fn probe() { slot.queue(wake); }",
        "fn probe() { if let Some(Participant::Baton(s)) = state.participants.get(&target) { s.queue(wake); } }",
        "macro_rules! park_leave { ($era:expr, $k:expr, $rx:expr) => {{ let seat = $era.park($k); $era.leave(seat, $rx); }}; } fn probe() {}",
        "macro_rules! raw_queue { ($slot:expr, $wake:expr, $right:expr) => { $slot.queue($wake, $right) }; } fn probe() {}",
        "macro_rules! raw_insert { ($era:expr, $k:expr, $tx:expr) => { $era.insert_signal($k, $tx) }; } fn probe() {}",
        "macro_rules! raw_rx { ($c:expr, $k:expr, $rx:expr) => { $c.era_signal_rx.lock().unwrap().insert($k, $rx) }; } fn probe() {}",
        "fn probe() { std::mem::replace(&mut *self.state(), ControlState::default()); }",
        "fn probe() { let g = &mut *self.state(); *g = ControlState::default(); }",
        "fn probe() { *Control::state(self) = ControlState::default(); }",
    ];
    assert_eq!(probes.len(), 43);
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

fn cond_is_seat_signal_key_mismatch(expr: &syn::Expr) -> bool {
    let syn::Expr::Binary(bin) = peel_group(expr) else {
        return false;
    };
    if !matches!(bin.op, syn::BinOp::Ne(_)) {
        return false;
    }
    let seat_key = |expr: &syn::Expr| is_key_field(expr, "seat");
    let signal_key = |expr: &syn::Expr| is_key_field(expr, "signal");
    (seat_key(&bin.left) && signal_key(&bin.right))
        || (signal_key(&bin.left) && seat_key(&bin.right))
}

fn is_key_field(expr: &syn::Expr, base: &str) -> bool {
    let syn::Expr::Field(field) = peel_group(expr) else {
        return false;
    };
    member_name(&field.member).as_deref() == Some("key")
        && single_ident(&field.base).as_deref() == Some(base)
}

fn block_calls_abort(block: &syn::Block) -> bool {
    struct Walk {
        hit: bool,
    }
    impl Visit<'_> for Walk {
        fn visit_expr_call(&mut self, node: &syn::ExprCall) {
            if call_path(&node.func).is_some_and(|path| {
                path.path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "abort")
            }) {
                self.hit = true;
            }
            visit::visit_expr_call(self, node);
        }
    }
    let mut walk = Walk { hit: false };
    walk.visit_block(block);
    walk.hit
}

fn leave_body_aborts_on_key_mismatch(block: &syn::Block) -> bool {
    struct Walk {
        hit: bool,
    }
    impl Visit<'_> for Walk {
        fn visit_expr_if(&mut self, node: &syn::ExprIf) {
            if cond_is_seat_signal_key_mismatch(&node.cond) && block_calls_abort(&node.then_branch)
            {
                self.hit = true;
            }
            visit::visit_expr_if(self, node);
        }
    }
    let mut walk = Walk { hit: false };
    walk.visit_block(block);
    walk.hit
}

/// True when some `fn leave` aborts from the then-branch of
/// `seat.key != signal.key` (either order). A `debug_assert` or a
/// comparison that does not call `abort` does not count.
fn source_leave_aborts_on_key_mismatch(source: &str) -> bool {
    let file = syn::parse_file(source).unwrap_or_else(|err| panic!("parse leave source: {err}"));
    struct Found(bool);
    impl Visit<'_> for Found {
        fn visit_item_fn(&mut self, node: &syn::ItemFn) {
            if node.sig.ident == "leave" && leave_body_aborts_on_key_mismatch(&node.block) {
                self.0 = true;
            }
            visit::visit_item_fn(self, node);
        }

        fn visit_impl_item_fn(&mut self, node: &syn::ImplItemFn) {
            if node.sig.ident == "leave" && leave_body_aborts_on_key_mismatch(&node.block) {
                self.0 = true;
            }
            visit::visit_impl_item_fn(self, node);
        }
    }
    let mut found = Found(false);
    found.visit_file(&file);
    found.0
}

#[test]
fn architecture_era_leave_compares_the_seat_key_with_the_signal() {
    let path = production_file_in(
        "neovm-eval",
        "emacs_core/runtime/eval/green/scheduler/era_turn.rs",
    );
    let source =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    assert!(
        source_leave_aborts_on_key_mismatch(&source),
        "leave must abort when the seat and the signal name different threads"
    );
    assert!(
        !source_leave_aborts_on_key_mismatch(
            "fn leave() { debug_assert!(!(seat.key != signal.key)); }"
        ),
        "a debug_assert around the comparison is not the abort"
    );
    assert!(
        !source_leave_aborts_on_key_mismatch(
            "fn leave() { if seat.key != signal.key { let _ = signal.key; } }"
        ),
        "the comparison without abort must not pass"
    );
    assert!(
        source_leave_aborts_on_key_mismatch(
            "fn leave() { if signal.key != seat.key { std::process::abort(); } }"
        ),
        "either operand order aborts from the then-branch"
    );
}
