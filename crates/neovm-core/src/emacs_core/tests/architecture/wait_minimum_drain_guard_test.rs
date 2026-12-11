//! GNU process.c:5487–5561 and :6016–6024 put a timer check between
//! ordinary targeted output and the MINIMUM turn's status notification.
//! The wait service owns both the proof that readiness can defer status work
//! and the separate drain of a target that was already ended.

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const WAIT_SOURCE: &str = "emacs_core/system/wait/mod.rs";
const TOKEN: &str = "WaitMinimumDrain";
const BIND: &str = "with_minimum_drain";
const DRAIN: &str = "drain_terminated_target_output";
const FIRST_PASS: &str = "service_wait_request_first_pass";
const BLOCK_ACTIVITY: &str = "service_wait_request_block_activity";
const PROCESS_SERVICE: &str = "service_wait_request_processes";
const MINIMUM_PASS: &str = "service_minimum_process_drain";
const COMPLETE_WAIT: &str = "complete_wait_after_required_minimum_drain";
const WAIT_LOOP: &str = "wait_reading_process_output_inner";
const PHASES: &[&str] = &[
    FIRST_PASS,
    BLOCK_ACTIVITY,
    PROCESS_SERVICE,
    MINIMUM_PASS,
    COMPLETE_WAIT,
    WAIT_LOOP,
];

#[derive(Debug, Default, PartialEq, Eq)]
struct WaitDrainReferences {
    constructors: usize,
    bindings: usize,
    ended_drains: usize,
    phase_calls: Vec<&'static str>,
}

impl WaitDrainReferences {
    fn record(&mut self, name: &syn::Ident) {
        if name == TOKEN {
            self.constructors += 1;
        } else if name == BIND {
            self.bindings += 1;
        } else if name == DRAIN {
            self.ended_drains += 1;
        } else if let Some(&phase) = PHASES.iter().find(|&&phase| name == phase) {
            self.phase_calls.push(phase);
        }
    }
}

impl<'ast> Visit<'ast> for WaitDrainReferences {
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        if let Some(name) = node.path.segments.last().map(|segment| &segment.ident) {
            self.record(name);
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        self.record(&node.method);
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        if let Some(name) = node.path.segments.last().map(|segment| &segment.ident) {
            self.record(name);
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let tokens = node.tokens.to_string();
        assert!(
            !tokens
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .any(|word| [TOKEN, BIND, DRAIN].contains(&word) || PHASES.contains(&word)),
            "wait drain authority must remain visible to the syntax guard"
        );
        visit::visit_macro(self, node);
    }
}

fn wait_method<'a>(file: &'a syn::File, trait_name: &str, name: &str) -> &'a syn::ImplItemFn {
    let mut owner = None;
    for item in &file.items {
        let syn::Item::Impl(implementation) = item else {
            continue;
        };
        if !implementation
            .trait_
            .as_ref()
            .and_then(|(path, _)| path.segments.last())
            .is_some_and(|segment| segment.ident == trait_name)
        {
            continue;
        }
        for item in &implementation.items {
            if let syn::ImplItem::Fn(method) = item
                && method.sig.ident == name
            {
                assert!(
                    owner.replace(method).is_none(),
                    "multiple definitions of {trait_name}::{name}"
                );
            }
        }
    }
    owner.unwrap_or_else(|| panic!("missing {trait_name}::{name}"))
}

fn allowed_phase_calls(file: &syn::File) -> Vec<&'static str> {
    let context = "WaitContextExt";
    let loop_trait = "WaitProcessLoopExt";
    let poll = "service_wait_request_once_outcome";
    let poll_entry = wait_method(file, context, poll);
    assert!(
        matches!(poll_entry.block.stmts.as_slice(),
            [syn::Stmt::Expr(syn::Expr::MethodCall(call), None)]
            if call.method == PROCESS_SERVICE
                && matches!(call.args.last(), Some(syn::Expr::Path(pass))
                    if pass.path.segments.len() == 2
                        && pass.path.segments[0].ident == "WaitProcessPass"
                        && pass.path.segments[1].ident == "Poll")),
        "the standalone wait service must enter through Poll"
    );

    let callers: &[(&str, &str, &[&str])] = &[
        (context, poll, &[PROCESS_SERVICE]),
        (context, "wait_reading_process_output", &[WAIT_LOOP]),
        (loop_trait, FIRST_PASS, &[PROCESS_SERVICE]),
        (loop_trait, BLOCK_ACTIVITY, &[PROCESS_SERVICE]),
        (loop_trait, MINIMUM_PASS, &[PROCESS_SERVICE]),
        (loop_trait, COMPLETE_WAIT, &[MINIMUM_PASS]),
        (
            loop_trait,
            WAIT_LOOP,
            &[FIRST_PASS, COMPLETE_WAIT, BLOCK_ACTIVITY, COMPLETE_WAIT],
        ),
    ];
    let probes = [
        ("service_wait_request_first_pass_for_test", FIRST_PASS),
        (
            "service_wait_request_source_events_outcome_for_test",
            BLOCK_ACTIVITY,
        ),
        (
            "service_wait_request_block_activity_for_test",
            BLOCK_ACTIVITY,
        ),
    ];

    let mut allowed = Vec::new();
    for &(owner, name, expected) in callers {
        let mut references = WaitDrainReferences::default();
        references.visit_block(&wait_method(file, owner, name).block);
        assert_eq!(
            references.phase_calls, expected,
            "unexpected wait phases in {name}"
        );
        allowed.extend_from_slice(expected);
    }
    for (name, expected) in probes {
        let method = wait_method(file, context, name);
        assert!(
            method.attrs.iter().any(|attr| {
                attr.path().is_ident("cfg")
                    && attr.parse_args::<syn::MetaNameValue>().is_ok_and(|cfg| {
                        cfg.path.is_ident("feature")
                            && matches!(cfg.value, syn::Expr::Lit(syn::ExprLit {
                                lit: syn::Lit::Str(value), ..
                            }) if value.value() == "test-support")
                    })
            }),
            "{name} must require test-support"
        );
        let mut references = WaitDrainReferences::default();
        references.visit_block(&method.block);
        assert_eq!(
            references.phase_calls,
            [expected],
            "unexpected wait phase in {name}"
        );
        allowed.push(expected);
    }
    allowed.sort_unstable();
    allowed
}

#[test]
fn only_the_wait_process_service_owns_minimum_and_ended_drains() {
    let mut found_owner = false;
    for source in production_source_files() {
        let text = std::fs::read_to_string(&source.path)
            .unwrap_or_else(|error| panic!("read {}: {error}", source.path.display()));
        let is_wait = source.crate_dir == "neovm-system" && source.relative == WAIT_SOURCE;
        if !is_wait
            && ![TOKEN, BIND, DRAIN]
                .iter()
                .chain(PHASES)
                .any(|name| text.contains(name))
        {
            continue;
        }
        let file = syn::parse_file(&text)
            .unwrap_or_else(|error| panic!("parse {}: {error}", source.path.display()));
        let mut references = WaitDrainReferences::default();
        references.visit_file(&file);
        if is_wait {
            found_owner = true;
            assert!(
                file.items.iter().any(|item| {
                    matches!(item, syn::Item::Trait(owner)
                        if owner.ident == "WaitProcessLoopExt"
                            && matches!(owner.vis, syn::Visibility::Inherited))
                }),
                "the trait that owns the MINIMUM turn must be private"
            );
            let mut owner = WaitDrainReferences::default();
            owner.visit_block(&wait_method(&file, "WaitProcessLoopExt", PROCESS_SERVICE).block);
            assert_eq!(
                owner,
                WaitDrainReferences {
                    constructors: 1,
                    bindings: 1,
                    ended_drains: 1,
                    phase_calls: Vec::new(),
                }
            );
            owner.phase_calls = allowed_phase_calls(&file);
            references.phase_calls.sort_unstable();
            assert_eq!(
                references, owner,
                "authority escaped the wait process service"
            );
            assert!(
                file.items.iter().any(|item| {
                    matches!(item, syn::Item::Struct(token) if token.ident == TOKEN
                    && matches!(&token.fields, syn::Fields::Unnamed(fields)
                        if fields.unnamed.len() == 1
                            && matches!(fields.unnamed[0].vis, syn::Visibility::Inherited)))
                }),
                "the wait proof must have a private constructor"
            );
        } else {
            assert_eq!(
                references,
                WaitDrainReferences::default(),
                "wait drain authority escaped into {}",
                source.path.display(),
            );
        }
    }
    assert!(found_owner, "the wait service source is missing");
}
