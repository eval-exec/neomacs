//! Architecture guard for F6 QSBR blocking-wait suspension across `neovm-core`,
//! `neovm-eval`, `neovm-system`, `neomacs-layout-engine`, and frontend
//! `DisplayHost` impls (`neomacs`, `neomacs-display-runtime`, `neovm-display`)
//! (G6 / Item 3 / N1 / N2 / B.2 / B.5).
//!
//! **Scope & limits (fail-closed best-effort tripwire):**
//! A `syn`-based AST scanner cannot be sound and complete for UFCS calls,
//! function-pointer indirection, stored closures, or flow-sensitive branch
//! reachability. This test serves as a fail-closed regression tripwire; the
//! long-term structural ideal is type-level (gating blocking primitives behind
//! a linear `BlockingWaitToken` minted only by the suspend wrappers).
//!
//! **Intentional scope boundaries:**
//! - **Regular-file I/O is out of scope:** `std::fs::File::open`, `std::fs::read`,
//!   and `std::fs::read_to_string` (e.g. `load`, `insert-file-contents`) are
//!   bounded-latency filesystem operations that GNU Emacs also executes
//!   synchronously without yielding; stream `read_to_end` wraps are kept, while
//!   regular-file open/read calls remain unwrapped. Known limit: opening a
//!   named FIFO (`mkfifo`) via blocking `File::open` without `O_NONBLOCK` can
//!   block until a peer opens the other end and is not currently suspended.
//! - **Bounded render-command send (`thread_comm.rs`):** the 64-slot bounded
//!   render-command channel `send` to the non-mutator render thread is bounded
//!   frame-pacing latency, not a mutator/participant wait, and cannot deadlock
//!   with QSBR reclamation (the render thread is never a QSBR participant).
//!
//! Enforces six structural invariants across production source files:
//! 1. **Zero wide unpinned wrappers (N1 / B.5):** no production code may call
//!    the removed `with_reclaim_suspended_for_blocking_wait` (`&mut Context`)
//!    or `with_reclaim_suspended_for_process_wait` (`&ProcessManager`). Every
//!    mutator-facing OS wait must use `with_reclaim_suspended_for_os_wait`
//!    (`&ReclaimSuspendedToken`), `with_reclaim_suspended_for_wait_backend`
//!    (`&ProcessWaitBackend`), or `with_reclaim_suspended_for_display_host`
//!    (`&mut dyn DisplayHost`).
//! 2. **Release-active F6 park assertion (B.2):** AST-verifies that
//!    `Context::assert_reclaim_inactive_for_park` in `eval/mod.rs` executes a
//!    release `assert!` (not `debug_assert!`) checking `is_inactive()`.
//! 3. **Broad primitive coverage (N2 / Round 5 / Round 6):** detects `sleep`
//!    (including single-segment `sleep(d)`), `park`/`park_timeout`,
//!    `recv`/`recv_timeout`, `wait_timeout`/`wait_while`/`wait_timeout_while`,
//!    `poller.wait`, `condvar.wait`, `child.wait`, `Command::{status, output, wait}`,
//!    `read_line`/`read_to_end`/`read_to_string`, 0-arg `.join()`,
//!    `libc::poll`/`waitpid`/`read`, `getaddrinfo`/`connect`/`to_socket_addrs`,
//!    `wait_for_backend_events`, `wait_for_events_snapshot`,
//!    `wait_for_process_events`, `wait_with_output`, and
//!    `wait_with_output_interruptible`.
//! 4. **Macro inspection (N2 / B.2 / Round 5 / Round 6):** visits expression
//!    arguments inside value-evaluating benign macros (`assert!`, `matches!`,
//!    `format!`, `println!`, `vec!`, `tracing::*!`, etc.) rather than skipping
//!    them, fails closed via token scanning whenever `syn::parse2::<syn::Expr>`
//!    fails (e.g. turbofish or closure commas inside a macro argument), and
//!    fails closed on `select!` or any unknown macro mentioning blocking tokens.
//! 5. **Frontend `DisplayHost` trait-impl scan (Round 5 / Round 6):** scans
//!    `neomacs`, `neomacs-display-runtime`, and `neovm-display` for
//!    `impl DisplayHost` methods that transitively block (e.g.
//!    `wait_for_initial_window_ready`, `resolve_image_sync`, clipboard
//!    `recv_timeout`, macOS `ns_read_file_name`) and injects them into the
//!    reverse call graph across core crates AND `neomacs-layout-engine` so
//!    every `LocalMain` / layout caller must be guarded.
//! 6. **Whole-graph AST caller-proof with ZERO comment-only root allowlists
//!    (B.2):** proves by reverse BFS over every non-guarded blocking site that
//!    every production caller path reaches an AST-verified barrier.
//!
//! Residual name lists and their one-line rationales:
//! - `receiver_mentions_any` (`poller`, `condvar`/`cvar`/`cv`/`wake`,
//!   `child`/`command`/`cmd`): disambiguates overloaded `.wait()`/`.status()`/
//!   `.output()` without full type inference.
//! - `is_compile_time_macro` / `is_value_eval_macro`: separates non-executing
//!   compile-time macros (`stringify!`, `cfg!`, `static_assert!`) from
//!   expression-evaluating macros whose arguments are AST-visited.
//! - `testkit_*` skip in `jit/aot.rs`: `#[doc(hidden)]` integration-test
//!   fixture builders compiled into the library solely for `tests/aot*.rs`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const GUARDED_CRATES: [&str; 4] = [
    "neovm-core",
    "neovm-eval",
    "neovm-system",
    "neomacs-layout-engine",
];

/// Mutator-facing blocking wait sites: every call here MUST occur lexically
/// inside `with_reclaim_suspended_for_os_wait(...)` or
/// `with_reclaim_suspended_for_wait_backend(...)`.
const REQUIRED_F6_GUARDED_SITES: [(&str, &str, &str); 15] = [
    (
        "emacs_core/system/dynamic_module/main_thread.rs",
        "run_on_main_thread_cooperative",
        "channel.recv",
    ),
    (
        "emacs_core/commands/minibuffer/read_entries.rs",
        "read_from_stdin_noninteractive",
        "io.read_line",
    ),
    (
        "emacs_core/runtime/eval/keyboard.rs",
        "wait_for_next_host_input_event",
        "sleep",
    ),
    (
        "emacs_core/runtime/eval/keyboard.rs",
        "wait_for_next_host_input_event",
        "channel.recv_timeout",
    ),
    (
        "emacs_core/runtime/threads/mod.rs",
        "builtin_thread_join",
        "sleep",
    ),
    (
        "emacs_core/system/callproc/mod.rs",
        "wait_for_process_output",
        "wait_with_output",
    ),
    (
        "emacs_core/system/process/bootstrap_vars.rs",
        "resolve_network_lookup_addresses",
        "net.getaddrinfo",
    ),
    (
        "emacs_core/system/process/types.rs",
        "connect_tcp_stream_socket",
        "net.connect",
    ),
    (
        "emacs_core/system/process/types.rs",
        "connect_unix_stream_socket",
        "net.connect",
    ),
    (
        "emacs_core/system/process/types.rs",
        "connect_unix_seqpacket_socket",
        "net.connect",
    ),
    (
        "emacs_core/system/wait/mod.rs",
        "block_for_wait_request",
        "sleep",
    ),
    (
        "emacs_core/system/wait/mod.rs",
        "block_for_wait_request",
        "wait_for_events_snapshot",
    ),
    // Live-admission Main blocking waits (N2: `live_admission.rs`):
    (
        "emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        "rollback",
        "thread.join",
    ),
    (
        "emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        "transfer_to_keeper",
        "thread.join",
    ),
    (
        "emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        "await_ready",
        "channel.recv",
    ),
];

fn cfg_is_test_only(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::NameValue(nv) => {
            nv.path.is_ident("feature")
                && matches!(
                    &nv.value,
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) if matches!(s.value().as_str(), "test-support" | "redisplay-test-policy")
                )
        }
        syn::Meta::List(list) => {
            if list.path.is_ident("all") {
                list.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|predicates| predicates.iter().any(cfg_is_test_only))
            } else if list.path.is_ident("any") {
                list.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|predicates| {
                    !predicates.is_empty() && predicates.iter().all(cfg_is_test_only)
                })
            } else {
                false
            }
        }
    }
}

fn cfg_is_not_unix(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::List(list) if list.path.is_ident("not") => list
            .parse_args::<syn::Meta>()
            .is_ok_and(|inner| matches!(inner, syn::Meta::Path(p) if p.is_ident("unix"))),
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|preds| preds.iter().any(cfg_is_not_unix)),
        _ => false,
    }
}

fn has_not_unix_cfg_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| cfg_is_not_unix(&meta))
    })
}

fn cfg_implies_unix(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(p) => p.is_ident("unix"),
        syn::Meta::NameValue(nv) => {
            nv.path.is_ident("target_os")
                && matches!(
                    &nv.value,
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) if matches!(s.value().as_str(), "linux" | "macos" | "freebsd" | "netbsd" | "openbsd")
                )
        }
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|preds| preds.iter().any(cfg_implies_unix)),
        _ => false,
    }
}

fn has_unix_only_cfg_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| cfg_implies_unix(&meta))
    })
}

fn has_test_only_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_is_test_only(&meta)))
    })
}

fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments.iter().map(|s| s.ident.to_string()).collect()
}

fn is_thread_spawn_path(path: &syn::Path) -> bool {
    let segs = path_segments(path);
    matches!(
        segs.as_slice(),
        [a, b] if a == "thread" && b == "spawn"
    ) || matches!(
        segs.as_slice(),
        [a, b, c] if a == "std" && b == "thread" && c == "spawn"
    )
}

fn classify_free_call_path(path: &syn::Path) -> Option<&'static str> {
    let segs = path_segments(path);
    match segs.as_slice() {
        [a] if a == "sleep" => Some("sleep"),
        [a, b] if a == "thread" && b == "sleep" => Some("sleep"),
        [a, b, c] if a == "std" && b == "thread" && c == "sleep" => Some("sleep"),
        [a] if a == "park" => Some("thread.park"),
        [a, b] if a == "thread" && b == "park" => Some("thread.park"),
        [a, b, c] if a == "std" && b == "thread" && c == "park" => Some("thread.park"),
        [a] if a == "park_timeout" => Some("thread.park_timeout"),
        [a, b] if a == "thread" && b == "park_timeout" => Some("thread.park_timeout"),
        [a, b, c] if a == "std" && b == "thread" && c == "park_timeout" => {
            Some("thread.park_timeout")
        }
        [a, b] if a == "libc" && b == "poll" => Some("libc::poll"),
        [a, b] if a == "libc" && b == "waitpid" => Some("libc::waitpid"),
        [a, b] if a == "libc" && b == "read" => Some("libc::read"),
        [.., last] if last == "getaddrinfo" || last == "dns_lookup_addresses_suspended" => {
            Some("net.getaddrinfo")
        }
        [.., last] if last == "connect_socket_suspended" => Some("net.connect"),
        [.., ty, method]
            if matches!(
                ty.as_str(),
                "TcpStream" | "UnixStream" | "UdpSocket" | "UnixDatagram" | "Socket"
            ) && matches!(method.as_str(), "connect" | "connect_timeout") =>
        {
            Some("net.connect")
        }
        _ => None,
    }
}

fn expr_is_duration_zero(expr: &syn::Expr) -> bool {
    let text = quote_expr_compact(expr);
    text == "Duration::ZERO" || text == "std::time::Duration::ZERO" || text == "0"
}

fn expr_is_immediate_deadline(expr: &syn::Expr) -> bool {
    quote_expr_compact(expr).ends_with("ReadDeadline::Immediate")
}

fn expr_is_small_poll_timeout_ms(expr: &syn::Expr) -> bool {
    quote_expr_compact(expr)
        .parse::<u64>()
        .is_ok_and(|ms| ms <= 10)
}

fn impl_self_type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(p) => {
            let last = p.path.segments.last()?;
            let name = last.ident.to_string();
            if matches!(
                name.as_str(),
                "Arc" | "Rc" | "Box" | "Option" | "MutexGuard" | "Ref" | "RefMut"
            ) && let syn::PathArguments::AngleBracketed(args) = &last.arguments
                && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
            {
                return impl_self_type_name(inner);
            }
            Some(name)
        }
        syn::Type::Reference(r) => impl_self_type_name(&r.elem),
        syn::Type::Paren(p) => impl_self_type_name(&p.elem),
        syn::Type::ImplTrait(it) => it.bounds.iter().find_map(|bound| match bound {
            syn::TypeParamBound::Trait(tb) => tb
                .path
                .segments
                .last()
                .map(|seg| format!("impl:{}", seg.ident)),
            _ => None,
        }),
        syn::Type::TraitObject(to) => to.bounds.iter().find_map(|bound| match bound {
            syn::TypeParamBound::Trait(tb) => tb
                .path
                .segments
                .last()
                .map(|seg| format!("dyn:{}", seg.ident)),
            _ => None,
        }),
        _ => None,
    }
}

fn expr_constructed_type_name(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Call(c) => {
            if let syn::Expr::Path(p) = &*c.func
                && p.path.segments.len() >= 2
            {
                let ty_seg = &p.path.segments[p.path.segments.len() - 2];
                let name = ty_seg.ident.to_string();
                if matches!(
                    name.as_str(),
                    "Arc"
                        | "Rc"
                        | "Box"
                        | "Option"
                        | "Result"
                        | "Mutex"
                        | "RefCell"
                        | "Cell"
                        | "Vec"
                        | "VecDeque"
                ) {
                    return None;
                }
                let fn_name = p.path.segments.last()?.ident.to_string();
                if name == "io" && fn_name == "stdout" {
                    return Some("Stdout".to_owned());
                }
                if name == "io" && fn_name == "stderr" {
                    return Some("Stderr".to_owned());
                }
                if name
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_uppercase())
                {
                    return Some(name);
                }
            }
            None
        }
        syn::Expr::Struct(s) => s.path.segments.last().map(|seg| seg.ident.to_string()),
        syn::Expr::MethodCall(m) => {
            if matches!(m.method.to_string().as_str(), "expect" | "unwrap" | "ok") {
                expr_constructed_type_name(&m.receiver)
            } else {
                None
            }
        }
        syn::Expr::Try(t) => expr_constructed_type_name(&t.expr),
        syn::Expr::Reference(r) => expr_constructed_type_name(&r.expr),
        syn::Expr::Paren(p) => expr_constructed_type_name(&p.expr),
        _ => None,
    }
}

fn receiver_ident_and_field(expr: &syn::Expr) -> (Option<String>, Option<String>) {
    match expr {
        syn::Expr::Path(p) => (p.path.get_ident().map(|id| id.to_string()), None),
        syn::Expr::Field(f) => {
            let field = match &f.member {
                syn::Member::Named(id) => Some(id.to_string()),
                syn::Member::Unnamed(_) => None,
            };
            (None, field)
        }
        syn::Expr::Reference(r) => receiver_ident_and_field(&r.expr),
        syn::Expr::Paren(p) => receiver_ident_and_field(&p.expr),
        _ => (None, None),
    }
}

fn expr_is_self(expr: &syn::Expr) -> bool {
    matches!(
        expr,
        syn::Expr::Path(p) if p.path.is_ident("self")
    )
}

fn expr_mentions_wnohang(expr: &syn::Expr) -> bool {
    quote_expr_compact(expr).contains("WNOHANG")
}

fn quote_expr_compact(expr: &syn::Expr) -> String {
    match expr {
        syn::Expr::Path(p) => path_segments(&p.path).join("::"),
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(i),
            ..
        }) => i.base10_digits().to_owned(),
        syn::Expr::Binary(b) => format!(
            "{}|{}",
            quote_expr_compact(&b.left),
            quote_expr_compact(&b.right)
        ),
        syn::Expr::Paren(p) => quote_expr_compact(&p.expr),
        syn::Expr::Group(g) => quote_expr_compact(&g.expr),
        _ => String::new(),
    }
}

fn receiver_mentions_any(expr: &syn::Expr, needles: &[&str]) -> bool {
    match expr {
        syn::Expr::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| needles.iter().any(|n| s.ident.to_string().contains(n))),
        syn::Expr::Field(f) => match &f.member {
            syn::Member::Named(id) => needles.iter().any(|n| id.to_string().contains(n)),
            syn::Member::Unnamed(_) => false,
        },
        syn::Expr::Reference(r) => receiver_mentions_any(&r.expr, needles),
        syn::Expr::Paren(p) => receiver_mentions_any(&p.expr, needles),
        syn::Expr::MethodCall(m) => {
            needles.iter().any(|n| m.method.to_string().contains(n))
                || receiver_mentions_any(&m.receiver, needles)
        }
        _ => false,
    }
}

fn receiver_has_command_new(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Call(c) => {
            if let syn::Expr::Path(p) = &*c.func {
                let segs = path_segments(&p.path);
                if segs.len() >= 2
                    && segs[segs.len() - 2] == "Command"
                    && segs[segs.len() - 1] == "new"
                {
                    return true;
                }
            }
            false
        }
        syn::Expr::MethodCall(m) => receiver_has_command_new(&m.receiver),
        syn::Expr::Reference(r) => receiver_has_command_new(&r.expr),
        syn::Expr::Paren(p) => receiver_has_command_new(&p.expr),
        _ => false,
    }
}

/// Compile-time / declarative macros that do not evaluate runtime expressions.
fn is_compile_time_macro(name: &str) -> bool {
    matches!(
        name,
        "concat"
            | "stringify"
            | "env"
            | "option_env"
            | "include"
            | "include_str"
            | "include_bytes"
            | "compile_error"
            | "cfg"
            | "line"
            | "column"
            | "file"
            | "module_path"
            | "bitflags"
            | "thread_local"
            | "static_assert"
            | "assert_impl_all"
            | "assert_not_impl_any"
            | "instrument"
    )
}

/// Value-evaluating standard/logging macros whose expression arguments MUST be
/// AST-visited so blocking calls inside `assert!(...)`, `matches!(...)`,
/// `format!(...)`, `vec![...]`, etc. are never silently skipped.
fn is_value_eval_macro(name: &str) -> bool {
    matches!(
        name,
        "format"
            | "format_args"
            | "panic"
            | "unreachable"
            | "unimplemented"
            | "todo"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "eprintln"
            | "eprint"
            | "println"
            | "print"
            | "write"
            | "writeln"
            | "vec"
            | "matches"
            | "dbg"
            | "trace"
            | "debug"
            | "info"
            | "warn"
            | "error"
            | "event"
            | "span"
            | "trace_span"
            | "debug_span"
            | "info_span"
            | "warn_span"
            | "error_span"
    )
}

/// Split a macro's token stream on the FIRST top-level comma, returning
/// `(before, after)` if a comma was found. Used for `matches!(expr, pat [if guard])`
/// so commas inside turbofish or patterns in `pat [if guard]` do not break the guard.
fn split_macro_first_top_level_comma(
    stream: proc_macro2::TokenStream,
) -> (proc_macro2::TokenStream, Option<proc_macro2::TokenStream>) {
    let mut before = Vec::new();
    let mut iter = stream.into_iter();
    for tt in &mut iter {
        if let proc_macro2::TokenTree::Punct(ref p) = tt
            && p.as_char() == ','
        {
            return (before.into_iter().collect(), Some(iter.collect()));
        }
        before.push(tt);
    }
    (before.into_iter().collect(), None)
}

/// Split a macro's token stream on top-level commas and return each segment.
fn split_macro_top_level_commas(stream: proc_macro2::TokenStream) -> Vec<proc_macro2::TokenStream> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for tt in stream {
        if let proc_macro2::TokenTree::Punct(ref p) = tt
            && p.as_char() == ','
        {
            parts.push(current.into_iter().collect());
            current = Vec::new();
            continue;
        }
        current.push(tt);
    }
    if !current.is_empty() {
        parts.push(current.into_iter().collect());
    }
    parts
}

/// Strip leading `key =` or `?`/`%` tracing field syntax so the value
/// expression can be parsed as a `syn::Expr`.
fn strip_tracing_field_prefix(stream: proc_macro2::TokenStream) -> proc_macro2::TokenStream {
    let tokens: Vec<proc_macro2::TokenTree> = stream.into_iter().collect();
    // Look for top-level `=` (single `=`, not `==`) after an identifier/path.
    for i in 0..tokens.len() {
        if let proc_macro2::TokenTree::Punct(ref p) = tokens[i]
            && p.as_char() == '='
            && p.spacing() == proc_macro2::Spacing::Alone
            && (i == 0
                || !matches!(
                    &tokens[i - 1],
                    proc_macro2::TokenTree::Punct(prev)
                        if matches!(prev.as_char(), '=' | '!' | '<' | '>')
                ))
        {
            let rest = &tokens[i + 1..];
            let start = usize::from(matches!(
                rest.first(),
                Some(proc_macro2::TokenTree::Punct(q)) if matches!(q.as_char(), '?' | '%')
            ));
            return rest[start..].iter().cloned().collect();
        }
    }
    let start = usize::from(matches!(
        tokens.first(),
        Some(proc_macro2::TokenTree::Punct(q)) if matches!(q.as_char(), '?' | '%')
    ));
    tokens[start..].iter().cloned().collect()
}

fn token_stream_blocking_tokens(stream: proc_macro2::TokenStream) -> Vec<String> {
    let mut found = Vec::new();
    let tokens: Vec<proc_macro2::TokenTree> = stream.into_iter().collect();
    for (idx, tt) in tokens.iter().enumerate() {
        match tt {
            proc_macro2::TokenTree::Ident(id) => {
                let s = id.to_string();
                if matches!(
                    s.as_str(),
                    "sleep"
                        | "recv"
                        | "recv_mpsc"
                        | "recv_crossbeam"
                        | "recv_timeout"
                        | "recv_crossbeam_timeout"
                        | "wait"
                        | "wait_timeout"
                        | "wait_while"
                        | "wait_timeout_while"
                        | "park"
                        | "park_timeout"
                        | "waitpid"
                        | "join"
                        | "join_thread"
                        | "poll"
                        | "read"
                        | "read_line"
                        | "read_to_end"
                        | "read_to_string"
                        | "getaddrinfo"
                        | "dns_lookup_addresses_suspended"
                        | "connect"
                        | "connect_timeout"
                        | "connect_socket_suspended"
                        | "to_socket_addrs"
                ) {
                    found.push(s);
                } else if matches!(s.as_str(), "status" | "output")
                    && idx > 0
                    && matches!(&tokens[idx - 1], proc_macro2::TokenTree::Punct(p) if p.as_char() == '.')
                    && matches!(
                        tokens.get(idx + 1),
                        Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter() == proc_macro2::Delimiter::Parenthesis
                                && g.stream().is_empty()
                    )
                {
                    found.push(format!(".{s}()"));
                }
            }
            proc_macro2::TokenTree::Group(g) => {
                found.extend(token_stream_blocking_tokens(g.stream()));
            }
            _ => {}
        }
    }
    found
}

fn token_stream_contains_ident(stream: proc_macro2::TokenStream, target: &str) -> bool {
    for tt in stream {
        match tt {
            proc_macro2::TokenTree::Ident(id) if id == target => return true,
            proc_macro2::TokenTree::Group(g) if token_stream_contains_ident(g.stream(), target) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VisibilityScope {
    SameFile,
    ParentMod,
    /// `pub(in crate::...::mod_tail)` restricted to a named module subtree.
    InModTail(String),
    SameCrate,
    AnyCrate,
}

fn classify_visibility(vis: &syn::Visibility, in_trait_impl: bool) -> VisibilityScope {
    if in_trait_impl {
        return VisibilityScope::AnyCrate;
    }
    match vis {
        syn::Visibility::Inherited => VisibilityScope::SameFile,
        syn::Visibility::Public(_) => VisibilityScope::AnyCrate,
        syn::Visibility::Restricted(r) => {
            let segs = path_segments(&r.path);
            match segs.as_slice() {
                [s] if s == "self" => VisibilityScope::SameFile,
                [s] if s == "super" => VisibilityScope::ParentMod,
                [s] if s == "crate" => VisibilityScope::SameCrate,
                [.., tail] if segs.len() >= 2 => VisibilityScope::InModTail(tail.clone()),
                _ => VisibilityScope::SameCrate,
            }
        }
    }
}

fn visibility_more_restrictive(a: &VisibilityScope, b: &VisibilityScope) -> VisibilityScope {
    let rank = |v: &VisibilityScope| -> u8 {
        match v {
            VisibilityScope::SameFile => 0,
            VisibilityScope::ParentMod => 1,
            VisibilityScope::InModTail(_) => 2,
            VisibilityScope::SameCrate => 3,
            VisibilityScope::AnyCrate => 4,
        }
    };
    if rank(a) <= rank(b) {
        a.clone()
    } else {
        b.clone()
    }
}

fn rel_path_in_mod_tail(rel_path: &str, tail: &str) -> bool {
    rel_path
        .split('/')
        .any(|part| part == tail || part == format!("{tail}.rs"))
}

fn parent_mod_prefix(rel_path: &str) -> String {
    let dir = rel_path.rsplit_once('/').map_or("", |(d, _)| d);
    if rel_path.ends_with("/mod.rs") {
        dir.rsplit_once('/').map_or("", |(d, _)| d).to_owned()
    } else {
        dir.to_owned()
    }
}

fn path_within_mod_prefix(rel_path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    rel_path == format!("{prefix}.rs") || rel_path.starts_with(&format!("{prefix}/"))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FnId {
    crate_dir: String,
    rel_path: String,
    impl_self_ty: Option<String>,
    fn_name: String,
}

#[derive(Debug, Clone)]
struct FnDefMeta {
    id: FnId,
    is_method: bool,
    param_count: usize,
    visibility: VisibilityScope,
    impl_self_ty: Option<String>,
    impl_trait_name: Option<String>,
    checks_would_block: bool,
    binds_and_accepts_self_loopback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct WaitCallSite {
    crate_dir: String,
    rel_path: String,
    enclosing_fn: String,
    enclosing_self_ty: Option<String>,
    primitive: String,
    inside_f6_guard: bool,
    inside_spawned_thread: bool,
    after_inactive_assert: bool,
    after_native_stop: bool,
    non_blocking_proven: bool,
    bounded_would_block_poll: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CallEdge {
    caller_crate: String,
    caller_rel_path: String,
    caller_fn: String,
    caller_impl_self_ty: Option<String>,
    callee_name: String,
    is_method: bool,
    receiver_is_self: bool,
    receiver_ty: Option<String>,
    receiver_field: Option<String>,
    arg_count: usize,
    inside_f6_guard: bool,
    inside_spawned_thread: bool,
    after_inactive_assert: bool,
    after_native_stop: bool,
    non_blocking_proven: bool,
}

#[derive(Default)]
struct FnFrameState {
    fn_name: String,
    impl_self_ty: Option<String>,
    local_var_types: BTreeMap<String, String>,
    after_inactive_assert: bool,
    after_native_stop: bool,
    checks_would_block: bool,
    sets_nonblocking: bool,
    binds_and_accepts_self_loopback: bool,
    saw_local_addr: bool,
}

#[derive(Default)]
struct BlockingWaitScan {
    crate_dir: String,
    rel_path: String,
    skip_not_unix_items: bool,
    current_impl_self_ty: Option<String>,
    current_impl_trait_name: Option<String>,
    /// The trait whose items are being visited. A default method body is a
    /// function of its own: without a frame its calls would be attributed to
    /// `<top level>`, a caller-less root that cuts the reverse walk.
    current_trait_name: Option<String>,
    file_configures_o_nonblock: bool,
    file_mentions_types: BTreeSet<String>,
    impl_spawns_os_thread: BTreeSet<String>,
    impl_mentions_mutator_types: BTreeSet<String>,
    struct_field_types: Vec<(String, String)>,
    struct_vis: Vec<(String, VisibilityScope)>,
    trait_vis: Vec<(String, VisibilityScope)>,
    frames: Vec<FnFrameState>,
    f6_guard_depth: usize,
    spawned_thread_depth: usize,
    fn_defs: Vec<FnDefMeta>,
    sites: Vec<WaitCallSite>,
    edges: Vec<CallEdge>,
    forbidden_wrappers: Vec<(String, String, String)>,
    blocking_macros: Vec<(String, String, String)>,
    assert_reclaim_inactive_uses_release_assert: bool,
    with_published_receipt_roots_enters_native: bool,
    callproc_os_block_guarded: bool,
}

impl BlockingWaitScan {
    fn should_skip_item(&self, attrs: &[syn::Attribute]) -> bool {
        has_test_only_attr(attrs) || (self.skip_not_unix_items && has_not_unix_cfg_attr(attrs))
    }

    fn enclosing(&self) -> String {
        self.frames
            .last()
            .map(|f| f.fn_name.clone())
            .unwrap_or_else(|| "<top level>".to_owned())
    }

    fn after_inactive_assert(&self) -> bool {
        self.frames.last().is_some_and(|f| f.after_inactive_assert)
    }

    fn after_native_stop(&self) -> bool {
        self.frames.last().is_some_and(|f| f.after_native_stop)
    }

    fn record(&mut self, primitive: &str, non_blocking_proven: bool) {
        self.record_with_poll_bound(primitive, non_blocking_proven, false);
    }

    fn record_with_poll_bound(
        &mut self,
        primitive: &str,
        non_blocking_proven: bool,
        bounded_would_block_poll: bool,
    ) {
        self.sites.push(WaitCallSite {
            crate_dir: self.crate_dir.clone(),
            rel_path: self.rel_path.clone(),
            enclosing_fn: self.enclosing(),
            enclosing_self_ty: self.frames.last().and_then(|f| f.impl_self_ty.clone()),
            primitive: primitive.to_owned(),
            inside_f6_guard: self.f6_guard_depth > 0,
            inside_spawned_thread: self.spawned_thread_depth > 0,
            after_inactive_assert: self.after_inactive_assert(),
            after_native_stop: self.after_native_stop(),
            non_blocking_proven,
            bounded_would_block_poll,
        });
    }

    fn record_edge(
        &mut self,
        callee_name: String,
        is_method: bool,
        receiver_is_self: bool,
        receiver_ty: Option<String>,
        receiver_field: Option<String>,
        arg_count: usize,
        non_blocking_proven: bool,
    ) {
        self.edges.push(CallEdge {
            caller_crate: self.crate_dir.clone(),
            caller_rel_path: self.rel_path.clone(),
            caller_fn: self.enclosing(),
            caller_impl_self_ty: self.frames.last().and_then(|f| f.impl_self_ty.clone()),
            callee_name,
            is_method,
            receiver_is_self,
            receiver_ty,
            receiver_field,
            arg_count,
            inside_f6_guard: self.f6_guard_depth > 0,
            inside_spawned_thread: self.spawned_thread_depth > 0,
            after_inactive_assert: self.after_inactive_assert(),
            after_native_stop: self.after_native_stop(),
            non_blocking_proven,
        });
    }

    fn enter_fn(
        &mut self,
        sig: &syn::Signature,
        vis: &syn::Visibility,
        impl_self_ty: Option<String>,
        impl_trait_name: Option<String>,
        visit_body: impl FnOnce(&mut Self),
    ) {
        let is_method = sig
            .inputs
            .first()
            .is_some_and(|arg| matches!(arg, syn::FnArg::Receiver(_)));
        let param_count = sig
            .inputs
            .iter()
            .filter(|arg| matches!(arg, syn::FnArg::Typed(_)))
            .count();
        let mut local_var_types = BTreeMap::new();
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(pt) = arg
                && let syn::Pat::Ident(pi) = &*pt.pat
                && let Some(ty_name) = impl_self_type_name(&pt.ty)
            {
                local_var_types.insert(pi.ident.to_string(), ty_name);
            }
        }
        self.frames.push(FnFrameState {
            fn_name: sig.ident.to_string(),
            impl_self_ty: impl_self_ty.clone(),
            local_var_types,
            ..Default::default()
        });
        visit_body(self);
        let frame = self.frames.pop().expect("balanced frame stack");
        self.fn_defs.push(FnDefMeta {
            id: FnId {
                crate_dir: self.crate_dir.clone(),
                rel_path: self.rel_path.clone(),
                impl_self_ty: impl_self_ty.clone(),
                fn_name: frame.fn_name,
            },
            is_method,
            param_count,
            visibility: classify_visibility(vis, impl_trait_name.is_some()),
            impl_self_ty,
            impl_trait_name,
            checks_would_block: frame.checks_would_block,
            binds_and_accepts_self_loopback: frame.binds_and_accepts_self_loopback,
        });
    }
}

impl<'ast> Visit<'ast> for BlockingWaitScan {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if has_test_only_attr(&item.attrs) {
            return;
        }
        self.struct_vis.push((
            item.ident.to_string(),
            classify_visibility(&item.vis, false),
        ));
        if let syn::Fields::Named(named) = &item.fields {
            for field in &named.named {
                if let Some(ident) = &field.ident {
                    // Record an explicit wildcard sentinel when a field's type
                    // is unmodeled (tuples, arrays, fn pointers, etc.) so
                    // another struct's concrete field of the same name can
                    // never mask dynamic or opaque dispatch on this field.
                    let ty_name = impl_self_type_name(&field.ty).unwrap_or_else(|| "*".to_owned());
                    self.struct_field_types.push((ident.to_string(), ty_name));
                }
            }
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if has_test_only_attr(&local.attrs) {
            return;
        }
        let (var_name, annotated_ty) = match &local.pat {
            syn::Pat::Ident(pi) => (Some(pi.ident.to_string()), None),
            syn::Pat::Type(pt) => {
                let name = match &*pt.pat {
                    syn::Pat::Ident(pi) => Some(pi.ident.to_string()),
                    _ => None,
                };
                (name, impl_self_type_name(&pt.ty))
            }
            _ => (None, None),
        };
        if let Some(var_name) = var_name {
            let inferred_ty = annotated_ty.or_else(|| {
                local
                    .init
                    .as_ref()
                    .and_then(|init| expr_constructed_type_name(&init.expr))
            });
            if let Some(ty) = inferred_ty
                && let Some(frame) = self.frames.last_mut()
            {
                frame.local_var_types.insert(var_name, ty);
            }
        } else if let syn::Pat::Tuple(tuple) = &local.pat
            && let Some(syn::Pat::Ident(first)) = tuple.elems.first()
            && let Some(init) = &local.init
            && let Some(ty) = expr_constructed_type_name(&init.expr)
            && ty == "RustConnection"
            && let Some(frame) = self.frames.last_mut()
        {
            frame.local_var_types.insert(first.ident.to_string(), ty);
        }
        visit::visit_local(self, local);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        if has_test_only_attr(&item.attrs) {
            return;
        }
        self.trait_vis.push((
            item.ident.to_string(),
            classify_visibility(&item.vis, false),
        ));
        let outer = self.current_trait_name.replace(item.ident.to_string());
        visit::visit_item_trait(self, item);
        self.current_trait_name = outer;
    }

    fn visit_trait_item_fn(&mut self, function: &'ast syn::TraitItemFn) {
        if self.should_skip_item(&function.attrs) {
            return;
        }
        if function.default.is_none() {
            return;
        }
        let trait_name = self.current_trait_name.clone();
        self.enter_fn(
            &function.sig,
            &syn::Visibility::Inherited,
            None,
            trait_name,
            |this| visit::visit_trait_item_fn(this, function),
        );
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if self.should_skip_item(&function.attrs) {
            return;
        }
        self.enter_fn(&function.sig, &function.vis, None, None, |this| {
            visit::visit_item_fn(this, function)
        });
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        if self.should_skip_item(&function.attrs) {
            return;
        }
        let self_ty = self.current_impl_self_ty.clone();
        let trait_name = self.current_impl_trait_name.clone();
        self.enter_fn(&function.sig, &function.vis, self_ty, trait_name, |this| {
            visit::visit_impl_item_fn(this, function)
        });
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !self.should_skip_item(&module.attrs) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !self.should_skip_item(&item.attrs) {
            let prev_ty = self.current_impl_self_ty.take();
            let prev_tr = self.current_impl_trait_name.take();
            self.current_impl_self_ty = impl_self_type_name(&item.self_ty);
            self.current_impl_trait_name = item
                .trait_
                .as_ref()
                .and_then(|(p, _)| p.segments.last().map(|s| s.ident.to_string()));
            visit::visit_item_impl(self, item);
            self.current_impl_self_ty = prev_ty;
            self.current_impl_trait_name = prev_tr;
        }
    }

    fn visit_expr_block(&mut self, block: &'ast syn::ExprBlock) {
        if !has_test_only_attr(&block.attrs) {
            visit::visit_expr_block(self, block);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        let test_only = match stmt {
            syn::Stmt::Local(local) => has_test_only_attr(&local.attrs),
            syn::Stmt::Expr(expr, _) => match expr {
                syn::Expr::Block(b) => has_test_only_attr(&b.attrs),
                syn::Expr::If(i) => has_test_only_attr(&i.attrs),
                _ => false,
            },
            syn::Stmt::Macro(m) => has_test_only_attr(&m.attrs),
            syn::Stmt::Item(_) => false,
        };
        if !test_only {
            visit::visit_stmt(self, stmt);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segs = path_segments(path);
        if let Some(ident) = segs.last() {
            if matches!(
                ident.as_str(),
                "O_NONBLOCK" | "NONBLOCK" | "set_nonblocking" | "F_SETFL" | "FIONBIO"
            ) {
                self.file_configures_o_nonblock = true;
            }
            if ident
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_uppercase())
            {
                self.file_mentions_types.insert(ident.clone());
            }
            let is_error_detail_context =
                segs.len() >= 2 && segs[segs.len() - 2] == "ErrorDetail" && ident == "Context";
            if !is_error_detail_context
                && matches!(
                    ident.as_str(),
                    "Context"
                        | "ReclaimParticipant"
                        | "ReclaimRegistry"
                        | "TaggedHeap"
                        | "Mutator"
                        | "GreenRuntime"
                        | "Control"
                )
                && let Some(self_ty) = &self.current_impl_self_ty
            {
                self.impl_mentions_mutator_types.insert(self_ty.clone());
            }
            if matches!(ident.as_str(), "WouldBlock" | "EAGAIN" | "EWOULDBLOCK")
                && let Some(frame) = self.frames.last_mut()
            {
                frame.checks_would_block = true;
            }
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        if self.rel_path == "emacs_core/runtime/eval/mod.rs"
            && self.enclosing() == "assert_reclaim_inactive_for_park"
            && name == "assert"
            && token_stream_contains_ident(mac.tokens.clone(), "is_inactive")
        {
            self.assert_reclaim_inactive_uses_release_assert = true;
        }
        if name == "select" {
            self.blocking_macros.push((
                self.rel_path.clone(),
                self.enclosing(),
                format!("{name}!"),
            ));
        } else if is_compile_time_macro(&name) {
            // Compile-time / declarative macro: does not execute at runtime.
        } else if name == "matches" {
            // `matches!(expr, pat [if guard])`: split ONLY on the first
            // top-level comma so commas inside turbofish/closures/patterns in
            // the `if guard` stay intact. On ANY parse failure (e.g. a
            // turbofish comma inside `expr`), fail closed by token-scanning
            // ALL of `mac.tokens`.
            let mut any_parse_failed = false;
            let (expr_ts, rest_opt) = split_macro_first_top_level_comma(mac.tokens.clone());
            match syn::parse2::<syn::Expr>(expr_ts) {
                Ok(expr) => self.visit_expr(&expr),
                Err(_) => any_parse_failed = true,
            }
            if !any_parse_failed && let Some(rest) = rest_opt {
                let toks: Vec<proc_macro2::TokenTree> = rest.into_iter().collect();
                if let Some(pos) = toks
                    .iter()
                    .position(|t| matches!(t, proc_macro2::TokenTree::Ident(id) if id == "if"))
                {
                    let guard_ts: proc_macro2::TokenStream =
                        toks[pos + 1..].iter().cloned().collect();
                    match syn::parse2::<syn::Expr>(guard_ts) {
                        Ok(guard_expr) => self.visit_expr(&guard_expr),
                        Err(_) => any_parse_failed = true,
                    }
                }
            }
            if any_parse_failed {
                let hits = token_stream_blocking_tokens(mac.tokens.clone());
                if !hits.is_empty() {
                    self.blocking_macros.push((
                        self.rel_path.clone(),
                        self.enclosing(),
                        format!("{name}! (unparsed tokens mention {})", hits.join(",")),
                    ));
                }
            }
        } else if is_value_eval_macro(&name) {
            // Visit expression arguments inside `assert!`, `vec!`, `format!`,
            // `println!`, `tracing::*!`, etc. so blocking calls nested inside
            // macro arguments are scanned like ordinary code; fail closed by
            // token-scanning ALL of `mac.tokens` whenever any argument fails
            // `syn::parse2::<syn::Expr>` (e.g. turbofish or closure commas).
            let mut any_parse_failed = false;
            let parts = split_macro_top_level_commas(mac.tokens.clone());
            for part in parts {
                let expr_ts = strip_tracing_field_prefix(part);
                match syn::parse2::<syn::Expr>(expr_ts) {
                    Ok(expr) => self.visit_expr(&expr),
                    Err(_) => any_parse_failed = true,
                }
            }
            if any_parse_failed {
                let hits = token_stream_blocking_tokens(mac.tokens.clone());
                if !hits.is_empty() {
                    self.blocking_macros.push((
                        self.rel_path.clone(),
                        self.enclosing(),
                        format!("{name}! (unparsed tokens mention {})", hits.join(",")),
                    ));
                }
            }
        } else {
            let hits = token_stream_blocking_tokens(mac.tokens.clone());
            if !hits.is_empty() {
                self.blocking_macros.push((
                    self.rel_path.clone(),
                    self.enclosing(),
                    format!("{name}! (mentions {})", hits.join(",")),
                ));
            }
        }
        visit::visit_macro(self, mac);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            if is_thread_spawn_path(&path.path) {
                if let Some(self_ty) = &self.current_impl_self_ty {
                    self.impl_spawns_os_thread.insert(self_ty.clone());
                }
                self.spawned_thread_depth += 1;
                for arg in &call.args {
                    self.visit_expr(arg);
                }
                self.spawned_thread_depth -= 1;
                return;
            }
            if let Some(last) = path.path.segments.last() {
                let callee = last.ident.to_string();
                let non_blocking = match classify_free_call_path(&path.path) {
                    Some("libc::poll") => {
                        call.args.iter().nth(2).is_some_and(expr_is_duration_zero)
                    }
                    Some("libc::waitpid") => {
                        call.args.iter().nth(2).is_some_and(expr_mentions_wnohang)
                    }
                    _ => false,
                };
                let receiver_is_self = path.qself.is_none()
                    && path.path.segments.len() == 2
                    && path.path.segments[0].ident == "Self";
                let receiver_ty = if receiver_is_self {
                    None
                } else if path.qself.is_none() && path.path.segments.len() >= 2 {
                    let prev = path.path.segments[path.path.segments.len() - 2]
                        .ident
                        .to_string();
                    prev.chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                        .then_some(prev)
                } else {
                    None
                };
                self.record_edge(
                    callee,
                    false,
                    receiver_is_self,
                    receiver_ty,
                    None,
                    call.args.len(),
                    non_blocking,
                );
            }
            if let Some(prim) = classify_free_call_path(&path.path) {
                let non_blocking = match prim {
                    "libc::poll" => call.args.iter().nth(2).is_some_and(expr_is_duration_zero),
                    "libc::waitpid" => call.args.iter().nth(2).is_some_and(expr_mentions_wnohang),
                    _ => false,
                };
                let bounded_poll = prim == "libc::poll"
                    && call
                        .args
                        .iter()
                        .nth(2)
                        .is_some_and(expr_is_small_poll_timeout_ms);
                self.record_with_poll_bound(prim, non_blocking, bounded_poll);
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if matches!(
            method.as_str(),
            "with_reclaim_suspended_for_blocking_wait" | "with_reclaim_suspended_for_process_wait"
        ) {
            self.forbidden_wrappers
                .push((self.rel_path.clone(), self.enclosing(), method.clone()));
        }
        if method == "assert_reclaim_inactive_for_park"
            && let Some(frame) = self.frames.last_mut()
        {
            frame.after_inactive_assert = true;
        }
        if matches!(
            method.as_str(),
            "enter_native"
                | "publish_native_owner"
                | "reclaim_from_context"
                | "with_published_receipt_roots"
        ) && let Some(frame) = self.frames.last_mut()
        {
            if method == "publish_native_owner"
                && self.rel_path == "emacs_core/runtime/eval/parallel_entry/keeper_driver.rs"
                && frame.fn_name == "with_published_receipt_roots"
            {
                self.with_published_receipt_roots_enters_native = true;
            }
            frame.after_native_stop = true;
        }
        if method == "local_addr"
            && let Some(frame) = self.frames.last_mut()
        {
            frame.saw_local_addr = true;
        }
        if method == "accept"
            && let Some(frame) = self.frames.last_mut()
            && frame.saw_local_addr
        {
            frame.binds_and_accepts_self_loopback = true;
        }
        if method == "set_nonblocking" {
            self.file_configures_o_nonblock = true;
            if call.args.first().is_some_and(|arg| {
                matches!(
                    arg,
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Bool(b),
                        ..
                    }) if b.value
                )
            }) && let Some(frame) = self.frames.last_mut()
            {
                frame.sets_nonblocking = true;
            }
        }
        if method == "spawn"
            && call
                .args
                .first()
                .is_some_and(|arg| matches!(arg, syn::Expr::Closure(_)))
        {
            if let Some(self_ty) = &self.current_impl_self_ty {
                self.impl_spawns_os_thread.insert(self_ty.clone());
            }
            self.visit_expr(&call.receiver);
            self.spawned_thread_depth += 1;
            for arg in &call.args {
                self.visit_expr(arg);
            }
            self.spawned_thread_depth -= 1;
            return;
        }
        if matches!(
            method.as_str(),
            "with_reclaim_suspended_for_os_wait"
                | "with_reclaim_suspended_for_wait_backend"
                | "with_reclaim_suspended_for_display_host"
                | "with_green_runtime_reclaim_suspended"
        ) {
            if self.rel_path == "emacs_core/system/callproc/mod.rs"
                && self.enclosing() == "wait_for_process_output"
            {
                self.callproc_os_block_guarded = true;
            }
            self.visit_expr(&call.receiver);
            self.f6_guard_depth += 1;
            for arg in &call.args {
                self.visit_expr(arg);
            }
            self.f6_guard_depth -= 1;
            return;
        }

        let non_blocking_backend = matches!(
            method.as_str(),
            "wait_for_backend_events" | "wait_for_events" | "wait_for_events_snapshot"
        ) && call.args.iter().any(expr_is_duration_zero);
        let non_blocking_edge = non_blocking_backend
            || (matches!(
                method.as_str(),
                "wait_registered_deadline" | "wait" | "wait_with"
            ) && call.args.iter().any(expr_is_immediate_deadline));
        let (recv_ident, recv_field) = receiver_ident_and_field(&call.receiver);
        let recv_ty = recv_ident.as_deref().and_then(|id| {
            self.frames
                .last()
                .and_then(|f| f.local_var_types.get(id).cloned())
        });
        let recv_ty_for_match = recv_ty.clone();
        self.record_edge(
            method.clone(),
            true,
            expr_is_self(&call.receiver),
            recv_ty,
            recv_field,
            call.args.len(),
            non_blocking_edge,
        );

        let is_command_recv = receiver_mentions_any(&call.receiver, &["command", "cmd"])
            || recv_ty_for_match.as_deref() == Some("Command")
            || receiver_has_command_new(&call.receiver);
        let is_child_recv = receiver_mentions_any(&call.receiver, &["child"])
            || recv_ty_for_match.as_deref() == Some("Child");

        match method.as_str() {
            "wait" if receiver_mentions_any(&call.receiver, &["poller"]) => {
                self.record("poller.wait", false);
            }
            "wait" if receiver_mentions_any(&call.receiver, &["condvar", "cvar", "cv", "wake"]) => {
                self.record("condvar.wait", false);
            }
            "wait" if call.args.is_empty() && (is_child_recv || is_command_recv) => {
                self.record("child.wait", false);
            }
            "status" if call.args.is_empty() && is_command_recv => {
                self.record("command.status", false);
            }
            "output" if call.args.is_empty() && is_command_recv => {
                self.record("command.output", false);
            }
            "read_line" => self.record("io.read_line", false),
            "read_to_end" => self.record("io.read_to_end", false),
            "read_to_string" => self.record("io.read_to_string", false),
            "connect" if call.args.len() == 1 => {
                let non_blocking = self.frames.last().is_some_and(|f| f.sets_nonblocking);
                self.record("net.connect", non_blocking);
            }
            "to_socket_addrs" if call.args.is_empty() => {
                self.record("net.to_socket_addrs", false);
            }
            "wait_timeout" => self.record("condvar.wait_timeout", false),
            "wait_while" => self.record("condvar.wait_while", false),
            "wait_timeout_while" => self.record("condvar.wait_timeout_while", false),
            "sleep" if call.args.len() == 1 => self.record("sleep", false),
            "recv" if call.args.is_empty() => self.record("channel.recv", false),
            "recv_mpsc" | "recv_crossbeam" if call.args.len() == 1 => {
                self.record("channel.recv", false);
            }
            "recv_timeout" => self.record("channel.recv_timeout", false),
            "recv_crossbeam_timeout" if call.args.len() == 2 => {
                self.record("channel.recv_timeout", false);
            }
            "join" if call.args.is_empty() => self.record("thread.join", false),
            "join_thread" if call.args.len() == 1 => self.record("thread.join", false),
            "wait_for_backend_events" => {
                self.record("wait_for_backend_events", non_blocking_backend);
            }
            "wait_for_events_snapshot" => {
                self.record("wait_for_events_snapshot", non_blocking_backend);
            }
            "wait_for_process_events" => self.record("wait_for_process_events", false),
            "wait_with_output" => self.record("wait_with_output", false),
            "wait_with_output_interruptible" => {
                self.record("wait_with_output_interruptible", false);
            }
            _ => {}
        }
        visit::visit_expr_method_call(self, call);
    }
}

#[test]
fn f6_blocking_wait_reclaim_guard() {
    let mut observed: Vec<WaitCallSite> = Vec::new();
    let mut all_edges: Vec<CallEdge> = Vec::new();
    let mut all_defs: Vec<FnDefMeta> = Vec::new();
    let mut trait_vis_map: BTreeMap<(String, String), VisibilityScope> = BTreeMap::new();
    let mut struct_vis_map: BTreeMap<(String, String), VisibilityScope> = BTreeMap::new();
    let mut field_type_candidates: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut files_configuring_o_nonblock: BTreeSet<(String, String)> = BTreeSet::new();
    let mut dirs_configuring_o_nonblock: BTreeSet<(String, String)> = BTreeSet::new();
    let mut types_opened_o_nonblock: BTreeSet<String> = BTreeSet::new();
    let mut pure_non_mutator_worker_types: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut forbidden_wrappers = Vec::new();
    let mut blocking_macros = Vec::new();
    let mut assert_reclaim_inactive_uses_release_assert = false;
    let mut with_published_receipt_roots_enters_native = false;
    let mut callproc_os_block_guarded = false;

    let mut guarded_sources: Vec<(String, String, std::path::PathBuf)> = production_source_files()
        .into_iter()
        .filter(|source| GUARDED_CRATES.contains(&source.crate_dir.as_str()))
        .filter(|source| {
            !(source.relative.split('/').any(|part| part == "tests")
                || source.relative.ends_with("_test.rs")
                || source.relative == "test_utils.rs"
                || source.relative == "test_support.rs")
        })
        .map(|source| (source.crate_dir, source.relative, source.path))
        .collect();
    // `neomacs-layout-engine` sits above `neovm-core` so it is not in
    // `production_source_roots::LOWER_CRATES`; include its production tree in
    // the guarded caller scan directly (Round 6 / F2).
    let layout_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/neovm-core has parent crates/")
        .join("neomacs-layout-engine")
        .join("src");
    assert!(
        layout_src.is_dir(),
        "F2 guard precondition failed: missing {}",
        layout_src.display()
    );
    collect_rs_files_in_dir(
        &layout_src,
        &layout_src,
        "neomacs-layout-engine",
        &mut guarded_sources,
    );

    // Parse every file once and record modules declared under a unix-only cfg
    // (e.g. `#[cfg(target_os = "linux")] pub mod fontconfig;`) so unreachable
    // `#[cfg(not(unix))]` items inside those files are not treated as live code.
    let mut parsed_sources = Vec::with_capacity(guarded_sources.len());
    let mut unix_only_modules: BTreeSet<(String, String)> = BTreeSet::new();
    for (crate_dir, relative, path) in guarded_sources {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let ast = syn::parse_file(&text)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        let mod_dir =
            if relative == "lib.rs" || relative == "main.rs" || relative.ends_with("/mod.rs") {
                relative.rsplit_once('/').map_or("", |(d, _)| d).to_owned()
            } else {
                relative.strip_suffix(".rs").unwrap_or(&relative).to_owned()
            };
        for item in &ast.items {
            if let syn::Item::Mod(m) = item
                && m.content.is_none()
                && has_unix_only_cfg_attr(&m.attrs)
            {
                let child = m.ident.to_string();
                let child_file = if mod_dir.is_empty() {
                    format!("{child}.rs")
                } else {
                    format!("{mod_dir}/{child}.rs")
                };
                let child_mod = if mod_dir.is_empty() {
                    format!("{child}/mod.rs")
                } else {
                    format!("{mod_dir}/{child}/mod.rs")
                };
                unix_only_modules.insert((crate_dir.clone(), child_file));
                unix_only_modules.insert((crate_dir.clone(), child_mod));
            }
        }
        parsed_sources.push((crate_dir, relative, ast));
    }

    for (crate_dir, relative, ast) in parsed_sources {
        let skip_not_unix_items =
            unix_only_modules.contains(&(crate_dir.clone(), relative.clone()));
        let mut scan = BlockingWaitScan {
            crate_dir: crate_dir.clone(),
            rel_path: relative.clone(),
            skip_not_unix_items,
            ..Default::default()
        };
        scan.visit_file(&ast);
        if scan.file_configures_o_nonblock {
            files_configuring_o_nonblock.insert((crate_dir.clone(), relative.clone()));
            dirs_configuring_o_nonblock.insert((crate_dir.clone(), parent_mod_prefix(&relative)));
            for ty in &scan.file_mentions_types {
                types_opened_o_nonblock.insert(ty.clone());
            }
        }
        for ty in &scan.impl_spawns_os_thread {
            if !scan.impl_mentions_mutator_types.contains(ty) {
                pure_non_mutator_worker_types.insert((
                    crate_dir.clone(),
                    relative.clone(),
                    ty.clone(),
                ));
            }
        }
        merge_scan_type_maps(
            &crate_dir,
            scan.struct_field_types,
            scan.struct_vis,
            scan.trait_vis,
            &mut field_type_candidates,
            &mut struct_vis_map,
            &mut trait_vis_map,
        );
        observed.extend(scan.sites);
        all_edges.extend(scan.edges);
        all_defs.extend(scan.fn_defs);
        forbidden_wrappers.extend(scan.forbidden_wrappers);
        blocking_macros.extend(scan.blocking_macros);
        assert_reclaim_inactive_uses_release_assert |=
            scan.assert_reclaim_inactive_uses_release_assert;
        with_published_receipt_roots_enters_native |=
            scan.with_published_receipt_roots_enters_native;
        callproc_os_block_guarded |= scan.callproc_os_block_guarded;
    }

    refine_def_visibilities(&mut all_defs, &struct_vis_map, &trait_vis_map);

    assert!(
        forbidden_wrappers.is_empty(),
        "N1/B.5 violation: forbidden wide unpinned wrapper still called: {forbidden_wrappers:#?}"
    );
    assert!(
        assert_reclaim_inactive_uses_release_assert,
        "B.2 proof precondition failed: Context::assert_reclaim_inactive_for_park must use release `assert!` (not `debug_assert!`) on `is_inactive()`"
    );
    assert!(
        with_published_receipt_roots_enters_native,
        "B.2 proof precondition failed: keeper_driver::with_published_receipt_roots must call `publish_native_owner`"
    );
    assert!(
        callproc_os_block_guarded,
        "N1/N2 proof precondition failed: callproc::wait_for_process_output must wrap OsBlock in `with_reclaim_suspended_for_os_wait`"
    );
    assert!(
        blocking_macros.is_empty(),
        "N2/B.2 fail-closed macro guard: unexpanded macro(s) mentioning blocking tokens (or `select!`): {blocking_macros:#?}"
    );

    // Index function metadata by `(crate_dir, rel_path, fn_name)`.
    let mut def_by_id: BTreeMap<FnId, Vec<&FnDefMeta>> = BTreeMap::new();
    for def in &all_defs {
        def_by_id.entry(def.id.clone()).or_default().push(def);
    }

    // Build reverse call graph across ALL 3 crates (NO hard-coded directory
    // allowlists): callee_name -> Vec<&CallEdge>. Disambiguate strictly by
    // Rust's own `syn::Visibility` privacy rules + `(is_method, arg_count)` +
    // AST receiver type!
    let mut callers_of: BTreeMap<String, Vec<&CallEdge>> = BTreeMap::new();
    for edge in &all_edges {
        callers_of
            .entry(edge.callee_name.clone())
            .or_default()
            .push(edge);
    }

    let workspace_crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/neovm-core has parent crates/");
    let crate_deps = load_workspace_crate_transitive_deps(workspace_crates);
    let trait_impl_types = collect_trait_impl_types(&all_defs);
    let edge_matches_def = |edge: &CallEdge, target: &FnId| -> bool {
        call_edge_matches_def(
            edge,
            target,
            &def_by_id,
            &field_type_candidates,
            &trait_vis_map,
            &trait_impl_types,
            &crate_deps,
        )
    };

    // AST-verified barrier check for any edge in the reverse call graph:
    let edge_is_ast_proven_safe = |edge: &CallEdge| -> bool {
        edge.inside_f6_guard
            || edge.inside_spawned_thread
            || edge.after_inactive_assert
            || edge.after_native_stop
            || edge.non_blocking_proven
            || (edge.caller_rel_path == "emacs_core/system/callproc/mod.rs"
                && edge.caller_fn == "wait_for_process_output")
    };

    // Reverse BFS proof starting from ANY unguarded blocking site's enclosing function:
    // proves EVERY production caller path reaches an AST-verified barrier,
    // without stopping at any manual comment-only root allowlist!
    let mut unguarded_mutator_sites = Vec::new();
    let mut unguarded_paths: Vec<String> = Vec::new();

    for site in &observed {
        if site.non_blocking_proven
            || site.inside_spawned_thread
            || site.after_inactive_assert
            || site.after_native_stop
        {
            continue;
        }
        // AST-verified pure non-mutator OS worker type (`impl SelfTy` spawns
        // its own OS thread and references ZERO Context/ReclaimParticipant/
        // TaggedHeap/Mutator/GreenRuntime/Control types, so its local RPC and
        // Drop join cannot participate in or deadlock on QSBR backpressure).
        if let Some(self_ty) = &site.enclosing_self_ty
            && pure_non_mutator_worker_types.contains(&(
                site.crate_dir.clone(),
                site.rel_path.clone(),
                self_ty.clone(),
            ))
        {
            continue;
        }
        // AST-verified in-process self-loopback socketpair (e.g. Windows
        // `LoopbackWakeListener::into_pair_with` connecting to its own
        // `local_addr()` and calling `accept()` in the same function).
        if site.primitive == "net.connect"
            && def_by_id
                .get(&FnId {
                    crate_dir: site.crate_dir.clone(),
                    rel_path: site.rel_path.clone(),
                    impl_self_ty: site.enclosing_self_ty.clone(),
                    fn_name: site.enclosing_fn.clone(),
                })
                .is_some_and(|defs| defs.iter().any(|d| d.binds_and_accepts_self_loopback))
        {
            continue;
        }
        // AST-verified bounded `<= 10ms` `libc::poll` retry inside a function
        // that explicitly handles `WouldBlock` (e.g. PTY non-blocking EAGAIN).
        if site.bounded_would_block_poll
            && def_by_id
                .get(&FnId {
                    crate_dir: site.crate_dir.clone(),
                    rel_path: site.rel_path.clone(),
                    impl_self_ty: site.enclosing_self_ty.clone(),
                    fn_name: site.enclosing_fn.clone(),
                })
                .is_some_and(|defs| defs.iter().any(|d| d.checks_would_block))
        {
            continue;
        }
        // AST-verified O_NONBLOCK `libc::read`: enclosing function checks
        // `WouldBlock`/`EAGAIN`/`EWOULDBLOCK`, OR the defining file/module
        // configures `O_NONBLOCK`/`NONBLOCK`/`set_nonblocking`/`F_SETFL`, OR
        // the `impl SelfTy` type is opened with `O_NONBLOCK` in the AST.
        if site.primitive == "libc::read"
            && (files_configuring_o_nonblock
                .contains(&(site.crate_dir.clone(), site.rel_path.clone()))
                || dirs_configuring_o_nonblock
                    .contains(&(site.crate_dir.clone(), parent_mod_prefix(&site.rel_path)))
                || site
                    .enclosing_self_ty
                    .as_ref()
                    .is_some_and(|ty| types_opened_o_nonblock.contains(ty))
                || def_by_id
                    .get(&FnId {
                        crate_dir: site.crate_dir.clone(),
                        rel_path: site.rel_path.clone(),
                        impl_self_ty: site.enclosing_self_ty.clone(),
                        fn_name: site.enclosing_fn.clone(),
                    })
                    .is_some_and(|defs| defs.iter().any(|d| d.checks_would_block)))
        {
            continue;
        }
        // `wait_with_output_interruptible` in `wait_for_process_output` slices
        // its OS waits via `InterruptibleWaitStep::OsBlock` ->
        // `with_reclaim_suspended_for_os_wait` (AST-verified above).
        if site.rel_path == "emacs_core/system/callproc/mod.rs"
            && site.enclosing_fn == "wait_for_process_output"
            && site.primitive == "wait_with_output_interruptible"
        {
            continue;
        }
        // Integration-test-only `#[doc(hidden)] pub fn testkit_*` fixture
        // builders in `jit/aot.rs` (never called from production).
        if site.rel_path == "emacs_core/runtime/jit/aot.rs"
            && site.enclosing_fn.starts_with("testkit_")
        {
            continue;
        }
        let key = (
            site.rel_path.as_str(),
            site.enclosing_fn.as_str(),
            site.primitive.as_str(),
        );
        if REQUIRED_F6_GUARDED_SITES.contains(&key) {
            if !site.inside_f6_guard {
                unguarded_mutator_sites.push(site.clone());
            }
            continue;
        }
        if site.inside_f6_guard {
            continue;
        }

        // Not directly guarded at the site itself -> prove via whole-graph
        // reverse BFS that EVERY caller path reaches an AST-verified barrier!
        let start = FnId {
            crate_dir: site.crate_dir.clone(),
            rel_path: site.rel_path.clone(),
            impl_self_ty: site.enclosing_self_ty.clone(),
            fn_name: site.enclosing_fn.clone(),
        };
        let mut queue: VecDeque<(FnId, Vec<String>)> = VecDeque::new();
        let mut visited: BTreeSet<FnId> = BTreeSet::new();
        queue.push_back((
            start.clone(),
            vec![format!(
                "{}::{} [{}]",
                site.rel_path, site.enclosing_fn, site.primitive
            )],
        ));
        visited.insert(start);

        while let Some((callee_id, chain)) = queue.pop_front() {
            if callee_id.rel_path == "emacs_core/runtime/jit/aot.rs"
                && callee_id.fn_name.starts_with("testkit_")
            {
                continue;
            }
            let incoming: Vec<&CallEdge> = callers_of
                .get(&callee_id.fn_name)
                .map(|edges| {
                    edges
                        .iter()
                        .copied()
                        .filter(|e| edge_matches_def(e, &callee_id))
                        .collect()
                })
                .unwrap_or_default();

            if incoming.is_empty() {
                unguarded_paths.push(format!("ROOT: {}", chain.join(" <- ")));
                continue;
            }
            for edge in incoming {
                if edge_is_ast_proven_safe(edge) {
                    continue;
                }
                let caller_id = FnId {
                    crate_dir: edge.caller_crate.clone(),
                    rel_path: edge.caller_rel_path.clone(),
                    impl_self_ty: edge.caller_impl_self_ty.clone(),
                    fn_name: edge.caller_fn.clone(),
                };
                if caller_id == callee_id {
                    continue;
                }
                let mut next_chain = chain.clone();
                next_chain.push(format!("{}::{}", caller_id.rel_path, caller_id.fn_name));
                if visited.insert(caller_id.clone()) {
                    queue.push_back((caller_id, next_chain));
                }
            }
        }
    }

    let missing_required: Vec<_> = REQUIRED_F6_GUARDED_SITES
        .iter()
        .filter(|&&(rel, func, prim)| {
            !observed.iter().any(|s| {
                s.rel_path == rel
                    && s.enclosing_fn == func
                    && s.primitive == prim
                    && s.inside_f6_guard
            })
        })
        .copied()
        .collect();

    assert!(
        unguarded_mutator_sites.is_empty()
            && unguarded_paths.is_empty()
            && missing_required.is_empty(),
        "N2/B.2 F6 guard violations:\nunguarded_mutator_sites={unguarded_mutator_sites:#?}\nunguarded_paths={unguarded_paths:#?}\nmissing_required={missing_required:#?}"
    );

    // Round 5 item 4: scan frontend crates (`neomacs`, `neomacs-display-runtime`,
    // `neovm-display`) for `impl DisplayHost` methods that transitively invoke a
    // blocking wait, and prove every `LocalMain` / core caller reaches an
    // AST-verified F6 barrier (`with_reclaim_suspended_for_display_host` or
    // post-`assert_reclaim_inactive_for_park` native pump).
    let frontend_blocking_host_methods = scan_frontend_display_host_blocking_methods();
    assert!(
        frontend_blocking_host_methods
            .iter()
            .any(|(name, _, _)| name == "wait_for_initial_window_ready"),
        "Round 5 proof precondition failed: frontend DisplayHost scan must discover PrimaryWindowDisplayHost::wait_for_initial_window_ready (discovered={frontend_blocking_host_methods:#?})"
    );
    assert!(
        frontend_blocking_host_methods
            .iter()
            .any(|(name, _, _)| name == "resolve_image_sync"),
        "Round 6/F2 proof precondition failed: frontend DisplayHost scan must discover PrimaryWindowDisplayHost::resolve_image_sync (discovered={frontend_blocking_host_methods:#?})"
    );
    let mut unguarded_display_host_paths: Vec<String> = Vec::new();
    for (method_name, param_count, cause) in &frontend_blocking_host_methods {
        let Some(edges) = callers_of.get(method_name) else {
            continue;
        };
        for &edge in edges {
            if !edge.is_method || edge.arg_count != *param_count {
                continue;
            }
            if edge_is_ast_proven_safe(edge) {
                continue;
            }
            let start = FnId {
                crate_dir: edge.caller_crate.clone(),
                rel_path: edge.caller_rel_path.clone(),
                impl_self_ty: edge.caller_impl_self_ty.clone(),
                fn_name: edge.caller_fn.clone(),
            };
            let mut queue: VecDeque<(FnId, Vec<String>)> = VecDeque::new();
            let mut visited: BTreeSet<FnId> = BTreeSet::new();
            queue.push_back((
                start.clone(),
                vec![
                    format!("DisplayHost::{method_name} [{cause}]"),
                    format!("{}::{}", start.rel_path, start.fn_name),
                ],
            ));
            visited.insert(start);

            while let Some((callee_id, chain)) = queue.pop_front() {
                let incoming: Vec<&CallEdge> = callers_of
                    .get(&callee_id.fn_name)
                    .map(|es| {
                        es.iter()
                            .copied()
                            .filter(|e| edge_matches_def(e, &callee_id))
                            .collect()
                    })
                    .unwrap_or_default();
                if incoming.is_empty() {
                    unguarded_display_host_paths.push(format!("ROOT: {}", chain.join(" <- ")));
                    continue;
                }
                for inc in incoming {
                    if edge_is_ast_proven_safe(inc) {
                        continue;
                    }
                    let caller_id = FnId {
                        crate_dir: inc.caller_crate.clone(),
                        rel_path: inc.caller_rel_path.clone(),
                        impl_self_ty: inc.caller_impl_self_ty.clone(),
                        fn_name: inc.caller_fn.clone(),
                    };
                    if caller_id == callee_id {
                        continue;
                    }
                    let mut next_chain = chain.clone();
                    next_chain.push(format!("{}::{}", caller_id.rel_path, caller_id.fn_name));
                    if visited.insert(caller_id.clone()) {
                        queue.push_back((caller_id, next_chain));
                    }
                }
            }
        }
    }
    assert!(
        unguarded_display_host_paths.is_empty(),
        "Round 5 F6 guard violation: blocking DisplayHost trait-method impl(s) reached without F6 suspension:\n{unguarded_display_host_paths:#?}"
    );
}

fn collect_rs_files_in_dir(
    root: &std::path::Path,
    dir: &std::path::Path,
    crate_dir: &str,
    out: &mut Vec<(String, String, std::path::PathBuf)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            collect_rs_files_in_dir(root, &path, crate_dir, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if rel.ends_with("_test.rs") || rel == "test_utils.rs" || rel == "test_support.rs" {
                continue;
            }
            out.push((crate_dir.to_owned(), rel, path));
        }
    }
}

/// Refine trait-impl and inherent-impl visibility using the defining trait's
/// or struct's own visibility when defined in the scanned crate (e.g.
/// `pub(crate) trait SpawnedChildIo` stays `SameCrate`; `pub(in ...::green)
/// struct MainNativePump` stays confined to `green/`).
fn refine_def_visibilities(
    defs: &mut [FnDefMeta],
    struct_vis_map: &BTreeMap<(String, String), VisibilityScope>,
    trait_vis_map: &BTreeMap<(String, String), VisibilityScope>,
) {
    for def in defs {
        if let Some(trait_name) = &def.impl_trait_name {
            if let Some(tvis) = trait_vis_map.get(&(def.id.crate_dir.clone(), trait_name.clone())) {
                def.visibility = tvis.clone();
            }
        } else if let Some(self_ty) = &def.impl_self_ty
            && let Some(svis) = struct_vis_map.get(&(def.id.crate_dir.clone(), self_ty.clone()))
        {
            def.visibility = visibility_more_restrictive(&def.visibility, svis);
        }
    }
}

/// Parse `[dependencies]` in each scanned crate's `Cargo.toml` and compute the
/// transitive workspace crate dependency graph so cross-crate `pub` edges only
/// follow real Cargo dependency edges.
fn load_workspace_crate_transitive_deps(
    workspace_crates: &std::path::Path,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(workspace_crates) else {
        return direct;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest_path = path.join("Cargo.toml");
        let Ok(source) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(cargo) = toml::from_str::<toml::Value>(&source) else {
            continue;
        };
        let Some(crate_dir) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let mut deps = BTreeSet::new();
        if let Some(table) = cargo.get("dependencies").and_then(toml::Value::as_table) {
            for (dep_key, dep_val) in table {
                let pkg = dep_val
                    .as_table()
                    .and_then(|t| t.get("package"))
                    .and_then(toml::Value::as_str)
                    .unwrap_or(dep_key.as_str());
                deps.insert(pkg.to_owned());
            }
        }
        if let Some(targets) = cargo.get("target").and_then(toml::Value::as_table) {
            for target_cfg in targets.values() {
                if let Some(table) = target_cfg
                    .get("dependencies")
                    .and_then(toml::Value::as_table)
                {
                    for (dep_key, dep_val) in table {
                        let pkg = dep_val
                            .as_table()
                            .and_then(|t| t.get("package"))
                            .and_then(toml::Value::as_str)
                            .unwrap_or(dep_key.as_str());
                        deps.insert(pkg.to_owned());
                    }
                }
            }
        }
        direct.insert(crate_dir.to_owned(), deps);
    }

    let mut transitive: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for crate_dir in direct.keys() {
        let mut visited = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        if let Some(deps) = direct.get(crate_dir) {
            for dep in deps {
                if visited.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(deps) = direct.get(&cur) {
                for dep in deps {
                    if visited.insert(dep.clone()) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }
        transitive.insert(crate_dir.clone(), visited);
    }
    transitive
}

/// Collect all concrete `Self` types implementing each scanned trait.
fn collect_trait_impl_types(defs: &[FnDefMeta]) -> BTreeMap<String, BTreeSet<String>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for def in defs {
        if let (Some(trait_name), Some(self_ty)) = (&def.impl_trait_name, &def.impl_self_ty) {
            map.entry(trait_name.clone())
                .or_default()
                .insert(self_ty.clone());
        }
    }
    map
}

/// Merge one scanned file's field-type candidates and struct/trait visibilities
/// into the crate-wide maps, always widening visibility on same-crate name
/// collisions so callers are never over-restricted.
fn merge_scan_type_maps(
    crate_dir: &str,
    struct_field_types: Vec<(String, String)>,
    struct_vis: Vec<(String, VisibilityScope)>,
    trait_vis: Vec<(String, VisibilityScope)>,
    field_type_candidates: &mut BTreeMap<(String, String), BTreeSet<String>>,
    struct_vis_map: &mut BTreeMap<(String, String), VisibilityScope>,
    trait_vis_map: &mut BTreeMap<(String, String), VisibilityScope>,
) {
    for (field, ty) in struct_field_types {
        field_type_candidates
            .entry((crate_dir.to_owned(), field))
            .or_default()
            .insert(ty);
    }
    for (struct_name, vis) in struct_vis {
        struct_vis_map
            .entry((crate_dir.to_owned(), struct_name))
            .and_modify(|existing| {
                if visibility_more_restrictive(existing, &vis) == *existing {
                    *existing = vis.clone();
                }
            })
            .or_insert(vis);
    }
    for (trait_name, vis) in trait_vis {
        trait_vis_map
            .entry((crate_dir.to_owned(), trait_name))
            .and_modify(|existing| {
                if visibility_more_restrictive(existing, &vis) == *existing {
                    *existing = vis.clone();
                }
            })
            .or_insert(vis);
    }
}

/// Disambiguate a call edge against a candidate definition using Rust's own
/// `syn::Visibility` privacy rules, Cargo crate reachability, `(is_method,
/// arg_count)`, and AST receiver types.
fn call_edge_matches_def(
    edge: &CallEdge,
    target: &FnId,
    def_by_id: &BTreeMap<FnId, Vec<&FnDefMeta>>,
    field_type_candidates: &BTreeMap<(String, String), BTreeSet<String>>,
    trait_vis_map: &BTreeMap<(String, String), VisibilityScope>,
    trait_impl_types: &BTreeMap<String, BTreeSet<String>>,
    crate_deps: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    let Some(defs) = def_by_id.get(target) else {
        return true;
    };
    defs.iter().any(|d| {
        if d.is_method != edge.is_method || d.param_count != edge.arg_count {
            return false;
        }
        if edge.receiver_is_self
            && edge.caller_impl_self_ty.is_some()
            && edge.caller_impl_self_ty != d.impl_self_ty
        {
            return false;
        }
        if d.impl_trait_name.is_none()
            && let (Some(edge_ty), Some(def_ty)) = (&edge.receiver_ty, &d.impl_self_ty)
            && edge_ty != def_ty
        {
            return false;
        }
        if d.impl_trait_name.is_none()
            && let (Some(field), Some(def_ty)) = (&edge.receiver_field, &d.impl_self_ty)
            && let Some(cands) =
                field_type_candidates.get(&(edge.caller_crate.clone(), field.clone()))
            && !cands.contains("*")
            && !cands.iter().any(|c| c.len() == 1)
            && !cands.contains(def_ty)
        {
            return false;
        }
        if let Some(trait_name) = &d.impl_trait_name
            && trait_vis_map.contains_key(&(d.id.crate_dir.clone(), trait_name.clone()))
            && let Some(field) = &edge.receiver_field
            && let Some(cands) =
                field_type_candidates.get(&(edge.caller_crate.clone(), field.clone()))
            && !cands.contains("*")
            && !cands.iter().any(|c| c.len() == 1)
            && !cands.contains(&format!("dyn:{trait_name}"))
            && !cands.contains(&format!("impl:{trait_name}"))
            && let Some(impls) = trait_impl_types.get(trait_name)
            && !impls.iter().any(|i| i.len() == 1)
            && !cands.iter().any(|c| impls.contains(c))
        {
            return false;
        }
        match &d.visibility {
            VisibilityScope::SameFile => {
                edge.caller_crate == d.id.crate_dir && edge.caller_rel_path == d.id.rel_path
            }
            VisibilityScope::ParentMod => {
                edge.caller_crate == d.id.crate_dir
                    && path_within_mod_prefix(
                        &edge.caller_rel_path,
                        &parent_mod_prefix(&d.id.rel_path),
                    )
            }
            VisibilityScope::InModTail(tail) => {
                edge.caller_crate == d.id.crate_dir
                    && rel_path_in_mod_tail(&edge.caller_rel_path, tail)
            }
            VisibilityScope::SameCrate => edge.caller_crate == d.id.crate_dir,
            VisibilityScope::AnyCrate => {
                // Only require `caller_crate` to depend on `d.id.crate_dir` for
                // free functions, inherent methods, and traits defined inside
                // `d.id.crate_dir`. Cross-crate trait impls under dependency
                // inversion (e.g. `neovm-eval` calling `&dyn ImageCatalog`
                // implemented in `neomacs`) flow in the opposite Cargo direction.
                let trait_defined_externally = d.impl_trait_name.as_ref().is_some_and(|t| {
                    !trait_vis_map.contains_key(&(d.id.crate_dir.clone(), t.clone()))
                });
                trait_defined_externally
                    || edge.caller_crate == d.id.crate_dir
                    || crate_deps
                        .get(&edge.caller_crate)
                        .is_none_or(|deps| deps.contains(&d.id.crate_dir))
            }
        }
    })
}

/// Scans `crates/neomacs/src`, `crates/neomacs-display-runtime/src`,
/// `crates/neomacs-renderer-wgpu/src`, and `crates/neovm-display/src` to
/// discover every `impl DisplayHost` method that directly or transitively
/// invokes a blocking wait primitive.
fn scan_frontend_display_host_blocking_methods() -> Vec<(String, usize, String)> {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_crates = manifest_dir
        .parent()
        .expect("crates/neovm-core has parent crates/");
    let mut files = Vec::new();
    for crate_dir in [
        "neomacs",
        "neomacs-display-runtime",
        "neomacs-renderer-wgpu",
        "neovm-display",
    ] {
        let src = workspace_crates.join(crate_dir).join("src");
        if src.is_dir() {
            collect_rs_files_in_dir(&src, &src, crate_dir, &mut files);
        }
    }

    let mut sites = Vec::new();
    let mut edges = Vec::new();
    let mut defs = Vec::new();
    let mut field_type_candidates: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut struct_vis_map: BTreeMap<(String, String), VisibilityScope> = BTreeMap::new();
    let mut trait_vis_map: BTreeMap<(String, String), VisibilityScope> = BTreeMap::new();
    for (crate_dir, rel, path) in files {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let ast = syn::parse_file(&text)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        let mut scan = BlockingWaitScan {
            crate_dir: crate_dir.clone(),
            rel_path: rel,
            ..Default::default()
        };
        scan.visit_file(&ast);
        merge_scan_type_maps(
            &crate_dir,
            scan.struct_field_types,
            scan.struct_vis,
            scan.trait_vis,
            &mut field_type_candidates,
            &mut struct_vis_map,
            &mut trait_vis_map,
        );
        sites.extend(scan.sites);
        edges.extend(scan.edges);
        defs.extend(scan.fn_defs);
    }

    refine_def_visibilities(&mut defs, &struct_vis_map, &trait_vis_map);
    let workspace_crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/neovm-core has parent crates/");
    let crate_deps = load_workspace_crate_transitive_deps(workspace_crates);
    let trait_impl_types = collect_trait_impl_types(&defs);

    let mut def_by_id: BTreeMap<FnId, Vec<&FnDefMeta>> = BTreeMap::new();
    for def in &defs {
        def_by_id.entry(def.id.clone()).or_default().push(def);
    }
    let mut callers_of: BTreeMap<String, Vec<&CallEdge>> = BTreeMap::new();
    for edge in &edges {
        callers_of
            .entry(edge.callee_name.clone())
            .or_default()
            .push(edge);
    }

    let mut blocking_host_methods: BTreeMap<(String, usize), String> = BTreeMap::new();
    for site in &sites {
        if site.non_blocking_proven || site.inside_spawned_thread {
            continue;
        }
        let start = FnId {
            crate_dir: site.crate_dir.clone(),
            rel_path: site.rel_path.clone(),
            impl_self_ty: site.enclosing_self_ty.clone(),
            fn_name: site.enclosing_fn.clone(),
        };
        let mut queue: VecDeque<(FnId, String)> = VecDeque::new();
        let mut visited: BTreeSet<FnId> = BTreeSet::new();
        queue.push_back((
            start.clone(),
            format!(
                "{}::{} [{}]",
                site.rel_path, site.enclosing_fn, site.primitive
            ),
        ));
        visited.insert(start);

        while let Some((callee_id, cause)) = queue.pop_front() {
            if let Some(meta_list) = def_by_id.get(&callee_id) {
                for meta in meta_list {
                    if meta.impl_trait_name.as_deref() == Some("DisplayHost") {
                        blocking_host_methods
                            .entry((meta.id.fn_name.clone(), meta.param_count))
                            .or_insert_with(|| cause.clone());
                    }
                }
            }
            let Some(incoming) = callers_of.get(&callee_id.fn_name) else {
                continue;
            };
            for &edge in incoming {
                if edge.inside_spawned_thread || edge.non_blocking_proven {
                    continue;
                }
                if !call_edge_matches_def(
                    edge,
                    &callee_id,
                    &def_by_id,
                    &field_type_candidates,
                    &trait_vis_map,
                    &trait_impl_types,
                    &crate_deps,
                ) {
                    continue;
                }
                let caller_id = FnId {
                    crate_dir: edge.caller_crate.clone(),
                    rel_path: edge.caller_rel_path.clone(),
                    impl_self_ty: edge.caller_impl_self_ty.clone(),
                    fn_name: edge.caller_fn.clone(),
                };
                if visited.insert(caller_id.clone()) {
                    queue.push_back((
                        caller_id,
                        format!("{cause} <- {}::{}", edge.caller_rel_path, edge.caller_fn),
                    ));
                }
            }
        }
    }

    blocking_host_methods
        .into_iter()
        .map(|((name, params), cause)| (name, params, cause))
        .collect()
}

#[test]
fn b2_benign_macro_arguments_are_visited() {
    for (src, expected_prim) in [
        ("fn f() { assert!(child.wait().is_ok()); }", "child.wait"),
        (
            "fn f() { let _ = matches!(cmd.status(), Ok(_)); }",
            "command.status",
        ),
        ("fn f() { println!(\"{:?}\", rx.recv()); }", "channel.recv"),
        (
            "fn f() { let _ = format!(\"{:?}\", stdin.read_line(&mut s)); }",
            "io.read_line",
        ),
    ] {
        let ast = syn::parse_file(src).expect("valid snippet");
        let mut scan = BlockingWaitScan {
            crate_dir: "neovm-eval".to_owned(),
            rel_path: "probe.rs".to_owned(),
            ..Default::default()
        };
        scan.visit_file(&ast);
        assert!(
            scan.sites.iter().any(|s| s.primitive == expected_prim),
            "Round 5 negative control: value-eval macro must visit args and detect `{expected_prim}` in `{src}` (sites={:?})",
            scan.sites
        );
    }
}

#[test]
fn b2_macro_token_scan_fails_closed_on_wait_join_poll_read() {
    for src in [
        "fn f() { m!(child.wait()); }",
        "fn f() { m!(handle.join()); }",
        "fn f() { m!(poller.poll()); }",
        "fn f() { m!(libc::read(fd, buf, len)); }",
    ] {
        let ast = syn::parse_file(src).expect("valid snippet");
        let mut scan = BlockingWaitScan {
            crate_dir: "neovm-eval".to_owned(),
            rel_path: "probe.rs".to_owned(),
            ..Default::default()
        };
        scan.visit_file(&ast);
        assert!(
            !scan.blocking_macros.is_empty(),
            "B.2 negative control must fail closed on unexpandable blocking macro: {src}"
        );
    }
}

#[test]
fn f3_value_eval_macro_arg_parse_failure_fails_closed() {
    // Turbofish commas and closure parameter commas split under top-level comma
    // splitting so `syn::parse2::<syn::Expr>` fails on the fragments; the
    // scanner must fall back to token scanning and fail closed rather than
    // silently skipping the fragment.
    for src in [
        "fn f() { assert!(g::<A, B>(rx.recv())); }",
        "fn f() { assert!(run(|a, b| rx.recv())); }",
        "fn f() { let _ = matches!(x, Some(_) if g::<A, B>(rx.recv())); }",
        "fn f() { let _ = matches!(g::<A, B>(rx.recv()), Ok(_)); }",
    ] {
        let ast = syn::parse_file(src).expect("valid snippet");
        let mut scan = BlockingWaitScan {
            crate_dir: "neovm-eval".to_owned(),
            rel_path: "probe.rs".to_owned(),
            ..Default::default()
        };
        scan.visit_file(&ast);
        assert!(
            !scan.blocking_macros.is_empty()
                || scan.sites.iter().any(|s| s.primitive == "channel.recv"),
            "F3 negative control must fail closed when macro arg parsing fails: {src} (macros={:?}, sites={:?})",
            scan.blocking_macros,
            scan.sites
        );
    }
}

#[test]
fn reclaim_suspended_token_is_sealed_capability_witness() {
    use neovm_eval::emacs_core::eval::ReclaimSuspendedToken;

    // 1. Zero-sized, non-Copy/non-Clone, !Send/!Sync capability witness.
    static_assertions::assert_not_impl_any!(ReclaimSuspendedToken: Send, Sync, Copy, Clone);
    assert_eq!(std::mem::size_of::<ReclaimSuspendedToken>(), 0);

    // 2. AST proof: `ReclaimSuspendedToken` has only private fields and is
    //    constructed exclusively inside `with_reclaim_suspended_for_os_wait`
    //    (production) and `#[cfg(any(test, feature = "test-support"))] with_for_test`
    //    across the defining module and all of its child modules.
    struct TokenCtorScan {
        rel_path: String,
        in_token_impl: bool,
        /// Lexical stack mapping each identifier bound in that scope to
        /// `true` if it aliases `ReclaimSuspendedToken` and `false` if it
        /// shadows an outer alias with an unrelated item.
        alias_scopes: Vec<BTreeMap<String, bool>>,
        fn_stack: Vec<(String, bool)>,
        constructions: Vec<(String, String, bool)>,
    }
    impl TokenCtorScan {
        fn resolves_to_token(&self, ident: &str) -> bool {
            if ident == "ReclaimSuspendedToken" {
                return true;
            }
            for scope in self.alias_scopes.iter().rev() {
                if let Some(&is_token) = scope.get(ident) {
                    return is_token;
                }
            }
            false
        }

        fn is_token_ident(&self, ident: &str) -> bool {
            self.resolves_to_token(ident) || (self.in_token_impl && ident == "Self")
        }

        fn record_here(&mut self) {
            let (fn_name, is_test_only) = self
                .fn_stack
                .last()
                .cloned()
                .unwrap_or_else(|| ("<module>".to_owned(), false));
            self.constructions
                .push((self.rel_path.clone(), fn_name, is_test_only));
        }

        fn collect_use_tree(&self, tree: &syn::UseTree, bindings: &mut Vec<(String, bool)>) {
            match tree {
                syn::UseTree::Path(p) => self.collect_use_tree(&p.tree, bindings),
                syn::UseTree::Group(g) => {
                    for item in &g.items {
                        self.collect_use_tree(item, bindings);
                    }
                }
                syn::UseTree::Rename(r) => {
                    let target = r.ident.to_string();
                    bindings.push((r.rename.to_string(), self.resolves_to_token(&target)));
                }
                syn::UseTree::Name(n) => {
                    let name = n.ident.to_string();
                    if name != "ReclaimSuspendedToken" {
                        bindings.push((name, false));
                    }
                }
                syn::UseTree::Glob(_) => {}
            }
        }

        fn precollect_items_into_top_scope(&mut self, items: &[syn::Item]) {
            loop {
                let mut changed = false;
                let mut bindings: Vec<(String, bool)> = Vec::new();
                for item in items {
                    match item {
                        syn::Item::Use(u) => self.collect_use_tree(&u.tree, &mut bindings),
                        syn::Item::Type(t) => {
                            let is_token = impl_self_type_name(&t.ty)
                                .is_some_and(|name| self.resolves_to_token(&name));
                            bindings.push((t.ident.to_string(), is_token));
                        }
                        syn::Item::Struct(s) if s.ident != "ReclaimSuspendedToken" => {
                            bindings.push((s.ident.to_string(), false));
                        }
                        syn::Item::Enum(e) => bindings.push((e.ident.to_string(), false)),
                        syn::Item::Fn(f) => bindings.push((f.sig.ident.to_string(), false)),
                        _ => {}
                    }
                }
                let scope = self.alias_scopes.last_mut().expect("active scope");
                for (name, is_token) in bindings {
                    if scope.get(&name).copied() != Some(is_token) {
                        scope.insert(name, is_token);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }

        fn scan_macro_tokens(&mut self, stream: proc_macro2::TokenStream) {
            let tokens: Vec<proc_macro2::TokenTree> = stream.into_iter().collect();
            for (idx, tt) in tokens.iter().enumerate() {
                match tt {
                    proc_macro2::TokenTree::Ident(id) => {
                        let name = id.to_string();
                        if self.is_token_ident(&name)
                            && matches!(
                                tokens.get(idx + 1),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if matches!(
                                        g.delimiter(),
                                        proc_macro2::Delimiter::Parenthesis
                                            | proc_macro2::Delimiter::Brace
                                    )
                            )
                        {
                            self.record_here();
                        }
                    }
                    proc_macro2::TokenTree::Group(g) => self.scan_macro_tokens(g.stream()),
                    _ => {}
                }
            }
        }
    }
    impl<'ast> Visit<'ast> for TokenCtorScan {
        fn visit_file(&mut self, file: &'ast syn::File) {
            self.alias_scopes.push(BTreeMap::new());
            self.precollect_items_into_top_scope(&file.items);
            visit::visit_file(self, file);
            self.alias_scopes.pop();
        }
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            self.alias_scopes.push(BTreeMap::new());
            if let Some((_, items)) = &item.content {
                self.precollect_items_into_top_scope(items);
            }
            visit::visit_item_mod(self, item);
            self.alias_scopes.pop();
        }
        fn visit_block(&mut self, block: &'ast syn::Block) {
            self.alias_scopes.push(BTreeMap::new());
            let items: Vec<syn::Item> = block
                .stmts
                .iter()
                .filter_map(|stmt| match stmt {
                    syn::Stmt::Item(item) => Some(item.clone()),
                    _ => None,
                })
                .collect();
            self.precollect_items_into_top_scope(&items);
            visit::visit_block(self, block);
            self.alias_scopes.pop();
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            let prev = self.in_token_impl;
            self.in_token_impl = impl_self_type_name(&item.self_ty)
                .is_some_and(|name| self.resolves_to_token(&name));
            visit::visit_item_impl(self, item);
            self.in_token_impl = prev;
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            self.fn_stack
                .push((item.sig.ident.to_string(), has_test_only_attr(&item.attrs)));
            visit::visit_item_fn(self, item);
            self.fn_stack.pop();
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            self.fn_stack
                .push((item.sig.ident.to_string(), has_test_only_attr(&item.attrs)));
            visit::visit_impl_item_fn(self, item);
            self.fn_stack.pop();
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = &*call.func
                && let Some(last) = path.path.segments.last()
                && self.is_token_ident(&last.ident.to_string())
            {
                self.record_here();
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
            if let Some(last) = expr.path.segments.last()
                && self.is_token_ident(&last.ident.to_string())
            {
                self.record_here();
            }
            visit::visit_expr_struct(self, expr);
        }
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            let name = mac
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default();
            if is_compile_time_macro(&name) {
                // Compile-time macro does not construct runtime values.
            } else if name == "matches" {
                // `matches!(expr, pat [if guard])`: visit only `expr` and `guard`
                // so a pattern like `ReclaimSuspendedToken(_)` is not counted as
                // a constructor, falling back conservatively on parse failure.
                let mut any_parse_failed = false;
                let (expr_ts, rest_opt) = split_macro_first_top_level_comma(mac.tokens.clone());
                match syn::parse2::<syn::Expr>(expr_ts) {
                    Ok(expr) => self.visit_expr(&expr),
                    Err(_) => any_parse_failed = true,
                }
                if !any_parse_failed && let Some(rest) = rest_opt {
                    let toks: Vec<proc_macro2::TokenTree> = rest.into_iter().collect();
                    if let Some(pos) = toks
                        .iter()
                        .position(|t| matches!(t, proc_macro2::TokenTree::Ident(id) if id == "if"))
                    {
                        let guard_ts: proc_macro2::TokenStream =
                            toks[pos + 1..].iter().cloned().collect();
                        match syn::parse2::<syn::Expr>(guard_ts) {
                            Ok(guard_expr) => self.visit_expr(&guard_expr),
                            Err(_) => any_parse_failed = true,
                        }
                    }
                }
                if any_parse_failed {
                    self.scan_macro_tokens(mac.tokens.clone());
                }
            } else {
                self.scan_macro_tokens(mac.tokens.clone());
            }
            visit::visit_macro(self, mac);
        }
    }

    fn scan_token_constructions(rel_path: &str, ast: &syn::File) -> Vec<(String, String, bool)> {
        let mut scan = TokenCtorScan {
            rel_path: rel_path.to_owned(),
            in_token_impl: false,
            alias_scopes: Vec::new(),
            fn_stack: Vec::new(),
            constructions: Vec::new(),
        };
        scan.visit_file(ast);
        scan.constructions
    }

    let mut found_struct = false;
    let mut all_constructions = Vec::new();
    for src in production_source_files()
        .into_iter()
        .filter(|s| {
            s.crate_dir == "neovm-eval" && s.relative.starts_with("emacs_core/runtime/eval/")
        })
        .filter(|s| {
            !(s.relative.split('/').any(|part| part == "tests") || s.relative.ends_with("_test.rs"))
        })
    {
        let ast = syn::parse_file(
            &std::fs::read_to_string(&src.path)
                .unwrap_or_else(|e| panic!("read {}: {e}", src.path.display())),
        )
        .unwrap_or_else(|e| panic!("parse {}: {e}", src.path.display()));
        if src.relative == "emacs_core/runtime/eval/mod.rs" {
            for item in &ast.items {
                if let syn::Item::Struct(s) = item
                    && s.ident == "ReclaimSuspendedToken"
                {
                    found_struct = true;
                    for field in &s.fields {
                        assert!(
                            matches!(field.vis, syn::Visibility::Inherited),
                            "ReclaimSuspendedToken fields must remain private so callers cannot forge a token"
                        );
                    }
                }
            }
        }
        all_constructions.extend(scan_token_constructions(&src.relative, &ast));
    }
    assert!(
        found_struct,
        "ReclaimSuspendedToken struct must be defined in eval/mod.rs"
    );
    let expected_constructions = vec![
        (
            "emacs_core/runtime/eval/mod.rs".to_owned(),
            "with_reclaim_suspended_for_os_wait".to_owned(),
            false,
        ),
        (
            "emacs_core/runtime/eval/mod.rs".to_owned(),
            "with_for_test".to_owned(),
            true,
        ),
    ];
    assert_eq!(
        all_constructions, expected_constructions,
        "ReclaimSuspendedToken may only be constructed in Context::with_reclaim_suspended_for_os_wait and test-only ReclaimSuspendedToken::with_for_test"
    );

    // Negative control: extra direct, aliased, and macro-wrapped constructors
    // in `eval/mod.rs` or a child module must all be caught.
    for (fixture_path, fixture_src, expected_fn) in [
        (
            "emacs_core/runtime/eval/mod.rs",
            "impl ReclaimSuspendedToken { pub fn forge() -> Self { Self(PhantomData) } }",
            "forge",
        ),
        (
            "emacs_core/runtime/eval/child.rs",
            "fn sneak() -> ReclaimSuspendedToken { ReclaimSuspendedToken(PhantomData) }",
            "sneak",
        ),
        (
            "emacs_core/runtime/eval/child.rs",
            "use self::ReclaimSuspendedToken as Token; fn forge_alias() -> ReclaimSuspendedToken { Token(std::marker::PhantomData) }",
            "forge_alias",
        ),
        (
            "emacs_core/runtime/eval/child.rs",
            "type Tok = ReclaimSuspendedToken; fn forge_type_alias() -> Tok { Tok(std::marker::PhantomData) }",
            "forge_type_alias",
        ),
        (
            "emacs_core/runtime/eval/mod.rs",
            "fn forge_macro() -> ReclaimSuspendedToken { vec![ReclaimSuspendedToken(std::marker::PhantomData)].pop().unwrap() }",
            "forge_macro",
        ),
        (
            "emacs_core/runtime/eval/child.rs",
            "fn forge_before_alias() -> ReclaimSuspendedToken { LateTok(std::marker::PhantomData) } use self::ReclaimSuspendedToken as LateTok;",
            "forge_before_alias",
        ),
    ] {
        let ast = syn::parse_file(fixture_src).expect("valid negative fixture");
        let hits = scan_token_constructions(fixture_path, &ast);
        assert!(
            hits.iter()
                .any(|(p, f, _)| p == fixture_path && f == expected_fn),
            "negative control must catch extra ReclaimSuspendedToken constructor in {fixture_path}::{expected_fn} (hits={hits:?})"
        );
    }

    // Positive non-construction controls: `matches!` patterns and shadowed/out-of-scope
    // aliases must NOT be miscounted as token constructions.
    for (fixture_path, fixture_src) in [
        (
            "emacs_core/runtime/eval/mod.rs",
            "fn inspect(tok: &ReclaimSuspendedToken) -> bool { matches!(tok, ReclaimSuspendedToken(_)) }",
        ),
        (
            "emacs_core/runtime/eval/child.rs",
            "fn scoped() { use self::ReclaimSuspendedToken as Token; let _ = std::any::type_name::<Token>(); } fn sibling() { struct Token(u8); let _ = Token(1); }",
        ),
    ] {
        let ast = syn::parse_file(fixture_src).expect("valid positive non-construction fixture");
        let hits = scan_token_constructions(fixture_path, &ast);
        assert!(
            hits.is_empty(),
            "non-construction fixture in {fixture_path} must report zero constructions (hits={hits:?})"
        );
    }

    // 3. AST proof: `path_detect_macos_main_thread_framework` requires
    //    `&ReclaimSuspendedToken`, preventing callers from scanning a module
    //    file while holding a pinned QSBR participant.
    let main_thread_src = production_source_files()
        .into_iter()
        .find(|s| {
            s.crate_dir == "neovm-system"
                && s.relative == "emacs_core/system/dynamic_module/main_thread.rs"
        })
        .expect("dynamic_module/main_thread.rs must exist");
    let main_thread_ast = syn::parse_file(
        &std::fs::read_to_string(&main_thread_src.path).expect("read main_thread.rs"),
    )
    .expect("parse main_thread.rs");
    let mut found_macho_scanner = false;
    for item in &main_thread_ast.items {
        if let syn::Item::Fn(func) = item
            && func.sig.ident == "path_detect_macos_main_thread_framework"
        {
            found_macho_scanner = true;
            let takes_token = func.sig.inputs.iter().any(|arg| {
                matches!(
                    arg,
                    syn::FnArg::Typed(pat_ty)
                        if matches!(&*pat_ty.ty, syn::Type::Reference(_))
                            && impl_self_type_name(&pat_ty.ty).as_deref()
                                == Some("ReclaimSuspendedToken")
                )
            });
            assert!(
                takes_token,
                "path_detect_macos_main_thread_framework must require &ReclaimSuspendedToken"
            );
        }
    }
    assert!(
        found_macho_scanner,
        "path_detect_macos_main_thread_framework must exist in dynamic_module/main_thread.rs"
    );

    // 4. Scanner coverage for `ReclaimSuspendedToken` methods and token-gated helpers.
    for (src, expected_prim) in [
        ("fn f(t: &ReclaimSuspendedToken) { t.sleep(d); }", "sleep"),
        (
            "fn f(t: &ReclaimSuspendedToken) { t.join_thread(h); }",
            "thread.join",
        ),
        (
            "fn f(t: &ReclaimSuspendedToken) { t.recv_crossbeam(&rx); }",
            "channel.recv",
        ),
        (
            "fn f(t: &ReclaimSuspendedToken) { t.recv_mpsc(&rx); }",
            "channel.recv",
        ),
        (
            "fn f(t: &ReclaimSuspendedToken) { t.recv_crossbeam_timeout(&rx, d); }",
            "channel.recv_timeout",
        ),
        (
            "fn f(t: &ReclaimSuspendedToken) { connect_socket_suspended(t, &s, &a); }",
            "net.connect",
        ),
        (
            "fn f(t: &ReclaimSuspendedToken) { dns_lookup_addresses_suspended(t, n, h); }",
            "net.getaddrinfo",
        ),
    ] {
        let ast = syn::parse_file(src).expect("valid snippet");
        let mut scan = BlockingWaitScan {
            crate_dir: "neovm-eval".to_owned(),
            rel_path: "probe.rs".to_owned(),
            ..Default::default()
        };
        scan.visit_file(&ast);
        assert!(
            scan.sites.iter().any(|s| s.primitive == expected_prim),
            "token capability method must be classified as `{expected_prim}` in `{src}` (sites={:?})",
            scan.sites
        );
    }

    // Opaque-macro fallback coverage for token capability methods and helpers.
    for src in [
        "fn f(t: &ReclaimSuspendedToken) { m!(t.join_thread(h)); }",
        "fn f(t: &ReclaimSuspendedToken) { m!(t.recv_crossbeam(&rx)); }",
        "fn f(t: &ReclaimSuspendedToken) { m!(t.recv_mpsc(&rx)); }",
        "fn f(t: &ReclaimSuspendedToken) { m!(t.recv_crossbeam_timeout(&rx, d)); }",
        "fn f(t: &ReclaimSuspendedToken) { m!(connect_socket_suspended(t, &s, &a)); }",
        "fn f(t: &ReclaimSuspendedToken) { m!(dns_lookup_addresses_suspended(t, n, h)); }",
    ] {
        let ast = syn::parse_file(src).expect("valid opaque-macro fixture");
        let mut scan = BlockingWaitScan {
            crate_dir: "neovm-eval".to_owned(),
            rel_path: "probe.rs".to_owned(),
            ..Default::default()
        };
        scan.visit_file(&ast);
        assert!(
            !scan.blocking_macros.is_empty(),
            "opaque-macro fallback must fail closed on token-gated blocking call in `{src}`"
        );
    }
}
