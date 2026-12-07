//! Architecture guard for E8-P clause C2 (publish-before-poll seam containment
//! and production poll-site enumeration).
//!
//! C2 (E4-VM-EXECUTOR-BRIEF §1-2, E8P-CONTRACT.md §C2): only values visible to
//! `publish_scan` may be live at a poll. This guard enforces two structural
//! invariants across all production source files:
//! 1. The six `world/poll.rs` safepoint wrappers (`poll_interp_call_entry`,
//!    `poll_interp_back_edge`, `poll_vm_back_edge`, `poll_vm_call`,
//!    `poll_serial_request`, `poll_region_refill`) are the sole production
//!    entry points into `Mutator::poll` (no unapproved production site may call
//!    them or add a new direct `owner.poll(...)` wrapper outside `world/poll.rs`).
//! 2. Every production `VmPoll` / `OwnerPoll` edge call (`vm_back_edge`,
//!    `vm_call`, `serial_request`, `vm_refill`, `interp_call_entry`,
//!    `interp_back_edge`) in `parallel_exec/{vm,engine}.rs` is explicitly
//!    enumerated, so adding a new poll site without auditing its published
//!    roots fails this guard.
//! 3. Every production wrapper call, in any file, runs inside the arguments
//!    of an `OwnerSerial::poll_running` call (or of a forwarder: a function
//!    whose own definition hands its poll parameter to `poll_running`), which
//!    raises the owner's park signal (`keeper_driver::ParkSignal`) for the
//!    span of a park; and every runtime `Mutator::with_native_extent` raises
//!    it in its body, since the extent's return waits out an open stop. A
//!    park without it can sit on a stop the keeper holds for a Main
//!    `thread-yield` loop that never ends its interval.

use std::collections::BTreeSet;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const WORLD_POLL_WRAPPERS: &[&str] = &[
    "poll_interp_call_entry",
    "poll_interp_back_edge",
    "poll_vm_back_edge",
    "poll_vm_call",
    "poll_serial_request",
    "poll_region_refill",
    "poll_nmjit_safepoint",
];

const PARALLEL_POLL_METHODS: &[&str] = &[
    "vm_back_edge",
    "vm_call",
    "serial_request",
    "vm_refill",
    "interp_call_entry",
    "interp_back_edge",
];

/// Enumerated, root-audited production `VmPoll` / `OwnerPoll` call sites.
/// Each entry is `(file, enclosing_fn, method_name)`.
const ALLOWED_POLL_METHOD_SITES: &[(&str, &str, &str)] = &[
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "run_with_code",
        "vm_refill",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "jump",
        "vm_back_edge",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "step_call",
        "vm_call",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "escape_inner",
        "vm_call",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "escape_inner",
        "serial_request",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "unwind_serial_escape",
        "serial_request",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/vm.rs",
        "unwind_plain_escape",
        "serial_request",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/engine.rs",
        "guard_key",
        "serial_request",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/engine.rs",
        "drive_inner",
        "interp_back_edge",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/engine.rs",
        "after_form",
        "interp_call_entry",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/engine.rs",
        "eval_call",
        "interp_call_entry",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/engine.rs",
        "record",
        "serial_request",
    ),
];

/// Enumerated production call sites of the `world/poll.rs` wrappers: the
/// owner-local VM's poll capability (phase 4 slice 1b). Each entry is
/// `(file, enclosing_fn, wrapper_name)`; every other production call is a
/// C2 ratchet breach.
const ALLOWED_WRAPPER_SITES: &[(&str, &str, &str)] = &[
    (
        "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
        "vm_back_edge",
        "poll_vm_back_edge",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
        "vm_call",
        "poll_vm_call",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
        "serial_request",
        "poll_serial_request",
    ),
    (
        "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
        "nmjit_safepoint",
        "poll_nmjit_safepoint",
    ),
    // INTERPRETER-r0 step 1: the serial VM's owner mode polls at its back
    // edges and calls through the section's port.
    (
        "emacs_core/runtime/eval/parallel_entry/owner_local.rs",
        "stop_or_interrupt",
        "poll_vm_back_edge",
    ),
];

/// The `OwnerSerial` method that carries the park signal.
const PARK_SIGNAL_POLL: &str = "poll_running";

/// The `ParkSignal` call that counts an owner as parked.
const PARK_SIGNAL_RAISE: &str = "parking";

/// The `Mutator` method whose return to `Mode::Running` waits out an open
/// stop (`OwnerSerial::native_extent_running`).
const NATIVE_EXTENT: &str = "with_native_extent";

/// Files whose `with_native_extent` calls must raise the park signal: the
/// runtime that runs parallel owners on the era's ring. The other
/// production callers are `neovm-value`'s restricted-Lisp handoff workers,
/// which cannot name `keeper_driver::ParkSignal` (a lower crate) and are not
/// owners on the keeper's ring.
const NATIVE_EXTENT_SCOPE: &str = "emacs_core/runtime/eval/";

fn cfg_is_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            list.path.is_ident("all")
                && list
                    .parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    )
                    .is_ok_and(|predicates| predicates.iter().any(cfg_is_test))
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("test")
            || (attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_is_test(&meta)))
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

/// The identifiers a function signature binds (`poll` in `poll: impl FnOnce`).
fn parameter_names(signature: &syn::Signature) -> BTreeSet<String> {
    signature
        .inputs
        .iter()
        .filter_map(|input| match input {
            syn::FnArg::Typed(typed) => match &*typed.pat {
                syn::Pat::Ident(ident) => Some(ident.ident.to_string()),
                _ => None,
            },
            syn::FnArg::Receiver(_) => None,
        })
        .collect()
}

/// One production function definition, and whether it hands one of its own
/// parameters to `poll_running` as an argument (`OwnerPoll::poll_with`): a
/// forwarder, whose callers' argument lists run under the park signal.
#[derive(Debug)]
struct Definition {
    name: String,
    forwards: bool,
}

/// Pass 1: every production function definition in a file, with what it
/// forwards. Forwarders are resolved from these definitions, never from a
/// name list.
#[derive(Default)]
struct DefinitionScan {
    definitions: Vec<Definition>,
    /// The functions around the cursor and the parameters each binds.
    functions: Vec<(usize, BTreeSet<String>)>,
}

impl DefinitionScan {
    fn enter(&mut self, signature: &syn::Signature) {
        self.definitions.push(Definition {
            name: signature.ident.to_string(),
            forwards: false,
        });
        self.functions
            .push((self.definitions.len() - 1, parameter_names(signature)));
    }
}

impl<'ast> Visit<'ast> for DefinitionScan {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attrs(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !test_only(impl_item_attrs(item)) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !test_only(trait_item_attrs(item)) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        self.enter(&function.sig);
        visit::visit_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        self.enter(&function.sig);
        visit::visit_impl_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_trait_item_fn(&mut self, function: &'ast syn::TraitItemFn) {
        self.enter(&function.sig);
        visit::visit_trait_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == PARK_SIGNAL_POLL
            && let Some((index, parameters)) = self.functions.last()
        {
            let forwards = call.args.iter().any(|argument| {
                matches!(argument, syn::Expr::Path(path)
                    if path.path.get_ident().is_some_and(|ident| parameters.contains(&ident.to_string())))
            });
            if forwards {
                self.definitions[*index].forwards = true;
            }
        }
        visit::visit_expr_method_call(self, call);
    }
}

/// The forwarders among `definitions`, by name. `Err` lists every name that
/// one definition forwards and another does not: a call by that name could
/// reach either, so the scan cannot count it as signalled (fail closed).
fn resolve_forwarders<'a>(
    definitions: impl IntoIterator<Item = &'a Definition>,
) -> Result<BTreeSet<String>, Vec<String>> {
    let mut forwarding = BTreeSet::new();
    let mut plain = BTreeSet::new();
    for definition in definitions {
        if definition.forwards {
            forwarding.insert(definition.name.clone());
        } else {
            plain.insert(definition.name.clone());
        }
    }
    let ambiguous: Vec<String> = forwarding.intersection(&plain).cloned().collect();
    if ambiguous.is_empty() {
        Ok(forwarding)
    } else {
        Err(ambiguous)
    }
}

#[derive(Debug)]
struct PollHit {
    line: usize,
    name: String,
    enclosing: Option<String>,
    /// Whether the call is lexically inside a `poll_running(...)` argument
    /// (or a resolved forwarder's).
    in_park_signal: bool,
}

#[derive(Debug)]
struct ExtentHit {
    line: usize,
    enclosing: Option<String>,
    /// Whether an argument of the call raises `ParkSignal::parking`.
    raises_park_signal: bool,
}

#[derive(Default)]
struct PollScan {
    wrapper_calls: Vec<PollHit>,
    method_calls: Vec<PollHit>,
    mutator_poll_calls: Vec<PollHit>,
    native_extents: Vec<ExtentHit>,
    functions: Vec<String>,
    /// Depth of `poll_running(...)` (or forwarder) argument lists around
    /// the cursor.
    park_signal_depth: usize,
    /// Forwarders resolved from the definitions (pass 1).
    forwarders: BTreeSet<String>,
}

/// Whether an expression calls `.parking()` anywhere inside it.
struct RaisesParkSignal(bool);

impl<'ast> Visit<'ast> for RaisesParkSignal {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == PARK_SIGNAL_RAISE {
            self.0 = true;
        }
        visit::visit_expr_method_call(self, call);
    }
}

impl<'ast> Visit<'ast> for PollScan {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attrs(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !test_only(impl_item_attrs(item)) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !test_only(trait_item_attrs(item)) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_impl_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_trait_item_fn(&mut self, function: &'ast syn::TraitItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_trait_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func
            && let Some(segment) = path.path.segments.last()
        {
            let ident = segment.ident.to_string();
            if WORLD_POLL_WRAPPERS.contains(&ident.as_str()) {
                use syn::spanned::Spanned;
                self.wrapper_calls.push(PollHit {
                    line: call.span().start().line,
                    name: ident,
                    enclosing: self.functions.last().cloned(),
                    in_park_signal: self.park_signal_depth > 0,
                });
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        use syn::spanned::Spanned;
        let method = call.method.to_string();
        if method == PARK_SIGNAL_POLL || self.forwarders.contains(&method) {
            self.visit_expr(&call.receiver);
            self.park_signal_depth += 1;
            for argument in &call.args {
                self.visit_expr(argument);
            }
            self.park_signal_depth -= 1;
            return;
        }
        if method == NATIVE_EXTENT {
            let mut raises = RaisesParkSignal(false);
            for argument in &call.args {
                raises.visit_expr(argument);
            }
            self.native_extents.push(ExtentHit {
                line: call.span().start().line,
                enclosing: self.functions.last().cloned(),
                raises_park_signal: raises.0,
            });
        }
        if PARALLEL_POLL_METHODS.contains(&method.as_str()) {
            self.method_calls.push(PollHit {
                line: call.span().start().line,
                name: method,
                enclosing: self.functions.last().cloned(),
                in_park_signal: self.park_signal_depth > 0,
            });
        } else if method == "poll" && call.args.len() == 1 {
            // `Mutator::poll(&mut self, roots)` takes exactly 1 argument (the
            // roots closure). Other `.poll(...)` methods in production take 0
            // (`WaitRegistration::poll`) or 2 (`Profiler::poll`) args.
            self.mutator_poll_calls.push(PollHit {
                line: call.span().start().line,
                name: method,
                enclosing: self.functions.last().cloned(),
                in_park_signal: self.park_signal_depth > 0,
            });
        }
        visit::visit_expr_method_call(self, call);
    }
}

/// The file's syntax, or `None` for a `#![cfg(test)]` file.
fn parse_production(source: &str) -> Option<syn::File> {
    let syntax = syn::parse_file(source).expect("parse source file");
    let test_file = syntax.attrs.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| cfg_is_test(&meta))
    });
    (!test_file).then_some(syntax)
}

fn definitions_in(syntax: &syn::File) -> Vec<Definition> {
    let mut scan = DefinitionScan::default();
    scan.visit_file(syntax);
    scan.definitions
}

fn scan_syntax(syntax: &syn::File, forwarders: &BTreeSet<String>) -> PollScan {
    let mut scan = PollScan {
        forwarders: forwarders.clone(),
        ..PollScan::default()
    };
    scan.visit_file(syntax);
    scan
}

/// One file scanned with the forwarders its own definitions resolve (the
/// planted-source rows).
fn scan_source_str(source: &str) -> PollScan {
    let Some(syntax) = parse_production(source) else {
        return PollScan::default();
    };
    let forwarders = resolve_forwarders(&definitions_in(&syntax)).expect("no ambiguous forwarder");
    scan_syntax(&syntax, &forwarders)
}

/// Every production file outside `tests/` directories, parsed once.
fn production_syntax() -> Vec<(String, syn::File)> {
    production_source_files()
        .into_iter()
        .filter(|file| !file.relative.split('/').any(|part| part == "tests"))
        .filter_map(|file| {
            let source = std::fs::read_to_string(&file.path).expect("read source file");
            parse_production(&source).map(|syntax| (file.relative, syntax))
        })
        .collect()
}

#[test]
fn c2_production_polls_stay_contained_in_world_poll_and_audited_sites() {
    let mut wrapper_offenders = Vec::new();
    let mut mutator_poll_offenders = Vec::new();
    let mut method_offenders = Vec::new();
    let mut observed_method_sites = BTreeSet::new();
    let mut observed_wrapper_sites = BTreeSet::new();

    for (relative, syntax) in production_syntax() {
        let scan = scan_syntax(&syntax, &BTreeSet::new());

        for hit in scan.wrapper_calls {
            let enclosing = hit.enclosing.as_deref().unwrap_or("<top level>");
            let allowed = ALLOWED_WRAPPER_SITES.iter().any(|&(f, func, wrapper)| {
                f == relative && func == enclosing && wrapper == hit.name
            });
            if allowed {
                observed_wrapper_sites.insert((relative.clone(), enclosing.to_owned(), hit.name));
                continue;
            }
            wrapper_offenders.push(format!(
                "{}:{}: {} called from {}",
                relative, hit.line, hit.name, enclosing,
            ));
        }

        for hit in scan.mutator_poll_calls {
            let allowed = relative == "emacs_core/runtime/eval/world/poll.rs"
                && hit
                    .enclosing
                    .as_deref()
                    .is_some_and(|f| WORLD_POLL_WRAPPERS.contains(&f))
                // `Mutator::poll` itself in `neovm-value` (if ever self-called) or
                // non-eval pollers like `FileWatcher::poll` / `ProcessPoller::poll`
                // outside `emacs_core/runtime/eval/` are unrelated types.
                || !relative.starts_with("emacs_core/runtime/eval/");
            if !allowed {
                mutator_poll_offenders.push(format!(
                    "{}:{}: direct 1-arg .poll() in {}",
                    relative,
                    hit.line,
                    hit.enclosing.as_deref().unwrap_or("<top level>"),
                ));
            }
        }

        for hit in scan.method_calls {
            let enclosing = hit.enclosing.as_deref().unwrap_or("<top level>");
            let allowed = ALLOWED_POLL_METHOD_SITES
                .iter()
                .any(|&(f, func, method)| f == relative && func == enclosing && method == hit.name);
            if !allowed {
                method_offenders.push(format!(
                    "{}:{}: .{}() called from {}",
                    relative, hit.line, hit.name, enclosing,
                ));
            } else {
                observed_method_sites.insert((relative.clone(), enclosing.to_owned(), hit.name));
            }
        }
    }

    assert!(
        wrapper_offenders.is_empty(),
        "C2 ratchet: unexpected production call to world/poll.rs wrapper (add to audit list when wiring production executor): {wrapper_offenders:?}"
    );
    assert!(
        mutator_poll_offenders.is_empty(),
        "C2 breach: direct Mutator::poll outside world/poll.rs wrappers: {mutator_poll_offenders:?}"
    );
    assert!(
        method_offenders.is_empty(),
        "C2 breach: unaudited production VmPoll/OwnerPoll site: {method_offenders:?}"
    );

    let mut stale = Vec::new();
    for &(file, func, method) in ALLOWED_POLL_METHOD_SITES {
        if !observed_method_sites.contains(&(file.to_owned(), func.to_owned(), method.to_owned())) {
            stale.push(format!("{file}::{func}::{method}"));
        }
    }
    for &(file, func, wrapper) in ALLOWED_WRAPPER_SITES {
        if !observed_wrapper_sites.contains(&(file.to_owned(), func.to_owned(), wrapper.to_owned()))
        {
            stale.push(format!("{file}::{func}::{wrapper}"));
        }
    }
    assert!(
        stale.is_empty(),
        "C2 ratchet drift: stale poll-site allowlist entries {stale:?}"
    );
}

#[test]
fn owner_polls_park_only_under_the_park_signal() {
    let files = production_syntax();
    let definitions: Vec<Definition> = files
        .iter()
        .flat_map(|(_, syntax)| definitions_in(syntax))
        .collect();
    let forwarders = resolve_forwarders(&definitions).unwrap_or_else(|ambiguous| {
        panic!(
            "a name both forwards its poll to `{PARK_SIGNAL_POLL}` and names a function that \
             does not, so a call by that name cannot be counted as signalled: {ambiguous:?}"
        )
    });
    assert!(
        forwarders.contains("poll_with"),
        "the scan resolved VmExec's `OwnerPoll::poll_with` from its definition: {forwarders:?}"
    );
    let mut unsignalled = Vec::new();
    let mut signalled = 0;
    let mut bare_extents = Vec::new();
    let mut signalled_extents = 0;
    for (relative, syntax) in &files {
        let scan = scan_syntax(syntax, &forwarders);
        for hit in scan.wrapper_calls {
            if hit.in_park_signal {
                signalled += 1;
            } else {
                unsignalled.push(format!(
                    "{relative}:{}: {} in {}",
                    hit.line,
                    hit.name,
                    hit.enclosing.as_deref().unwrap_or("<top level>")
                ));
            }
        }
        if relative.starts_with(NATIVE_EXTENT_SCOPE) {
            for hit in scan.native_extents {
                if hit.raises_park_signal {
                    signalled_extents += 1;
                } else {
                    bare_extents.push(format!(
                        "{relative}:{}: {NATIVE_EXTENT} in {}",
                        hit.line,
                        hit.enclosing.as_deref().unwrap_or("<top level>")
                    ));
                }
            }
        }
    }
    assert!(
        unsignalled.is_empty(),
        "an owner poll can park without raising the keeper's ring waiter: call the \
         wrapper inside `OwnerSerial::{PARK_SIGNAL_POLL}`: {unsignalled:?}"
    );
    // Every wrapper site in the C2 list is an owner poll.
    assert_eq!(
        signalled,
        ALLOWED_WRAPPER_SITES.len(),
        "the scan saw every owner poll site"
    );
    assert!(
        bare_extents.is_empty(),
        "a native extent's return can wait out a stop without raising the park signal: \
         raise `ParkSignal::{PARK_SIGNAL_RAISE}` in its body (`native_extent_running`): \
         {bare_extents:?}"
    );
    assert!(
        signalled_extents >= 1,
        "the scan saw `OwnerSerial::native_extent_running`'s extent"
    );
}

#[test]
fn the_park_signal_scan_sees_a_poll_outside_poll_running() {
    let planted = scan_source_str(
        r#"
        impl Port {
            fn signalled(&mut self, section: &mut S) {
                let _ = section.poll_running(|m, roots| poll_vm_call(m, roots), || Ok(Vec::new()));
            }
            fn bare(&mut self, section: &mut S) {
                let _ = section.with_running_mutator(|m| poll_vm_back_edge(m, || Ok(Vec::new())));
            }
            fn forwarded(&mut self, arena: &FrameArena) {
                let _ = self.poll_with(arena, |m, roots| poll_serial_request(m, roots));
            }
            fn poll_with(&mut self, arena: &FrameArena, poll: P) {
                let _ = self.section.poll_running(&closed, poll, || Ok(Vec::new()));
            }
        }
        "#,
    );
    let seen: Vec<_> = planted
        .wrapper_calls
        .iter()
        .map(|hit| (hit.name.as_str(), hit.in_park_signal))
        .collect();
    assert_eq!(
        seen,
        [
            ("poll_vm_call", true),
            ("poll_vm_back_edge", false),
            ("poll_serial_request", true)
        ]
    );
}

/// A forwarder is one by its definition: a `poll_with` that does not hand
/// its poll to `poll_running`, or a call to one defined nowhere, leaves the
/// wrapper unsignalled; a name that one definition forwards and another
/// does not is refused.
#[test]
fn the_park_signal_scan_resolves_forwarders_by_definition() {
    let not_forwarding = scan_source_str(
        r#"
        impl Port {
            fn forwarded(&mut self, arena: &FrameArena) {
                let _ = self.poll_with(arena, |m, roots| poll_serial_request(m, roots));
            }
            fn poll_with(&mut self, arena: &FrameArena, poll: P) {
                let _ = self.section.with_running_mutator(|m| poll(m, &mut || Ok(Vec::new())));
            }
        }
        "#,
    );
    assert!(!not_forwarding.wrapper_calls[0].in_park_signal);
    let defined_elsewhere = scan_source_str(
        r#"
        fn forwarded(port: &mut Port, arena: &FrameArena) {
            let _ = port.poll_with(arena, |m, roots| poll_serial_request(m, roots));
        }
        "#,
    );
    assert!(!defined_elsewhere.wrapper_calls[0].in_park_signal);
    let forwarding = syn::parse_file(
        "fn poll_with(s: &mut S, poll: P) { s.poll_running(&c, poll, || Ok(Vec::new())); }",
    )
    .expect("parse");
    let plain = syn::parse_file("fn poll_with(s: &mut S) { s.with_running_mutator(|_| ()); }")
        .expect("parse");
    let definitions: Vec<Definition> = definitions_in(&forwarding)
        .into_iter()
        .chain(definitions_in(&plain))
        .collect();
    assert_eq!(
        resolve_forwarders(&definitions),
        Err(vec!["poll_with".to_owned()])
    );
}

#[test]
fn the_park_signal_scan_sees_a_native_extent_without_the_signal() {
    let planted = scan_source_str(
        r#"
        impl Section {
            fn signalled(&mut self, park: ParkSignal<'_>, mutator: &mut Mutator<'_>) {
                let mut parked = None;
                let _ = mutator.with_native_extent(&[], |_| {
                    body();
                    parked = Some(park.parking());
                });
            }
            fn bare(&mut self, mutator: &mut Mutator<'_>) {
                let _ = mutator.with_native_extent(&[], |_| body());
            }
        }
        "#,
    );
    let seen: Vec<_> = planted
        .native_extents
        .iter()
        .map(|hit| (hit.enclosing.as_deref(), hit.raises_park_signal))
        .collect();
    assert_eq!(seen, [(Some("signalled"), true), (Some("bare"), false)]);
}

#[test]
fn c2_guard_flags_planted_direct_poll_and_unaudited_poll_site() {
    let planted = scan_source_str(
        r#"
        fn rogue_poll(owner: &mut Mutator<'_>, poll: &mut impl VmPoll, arena: &FrameArena) {
            let _ = owner.poll(|| Ok(Vec::new()));
            let _ = poll_vm_call(owner, || Ok(Vec::new()));
            let _ = poll.vm_back_edge(arena);
        }
        "#,
    );
    assert_eq!(planted.mutator_poll_calls.len(), 1);
    assert_eq!(planted.wrapper_calls.len(), 1);
    assert_eq!(planted.method_calls.len(), 1);
    assert_eq!(planted.method_calls[0].name, "vm_back_edge");
}
