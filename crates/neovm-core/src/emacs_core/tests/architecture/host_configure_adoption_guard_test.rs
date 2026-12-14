//! Source guard for GNU's ConfigureNotify adoption point.
//!
//! GNU reads X events and processes ConfigureNotify only inside
//! `XTread_socket` (`src/xterm.c:25671`, handler at `:21342, 21577-21590`),
//! reached from `x_wait_for_event` (`src/xterm.c:28432-28476`), `gobble_input`
//! (`src/keyboard.c:8072`) and the redisplay pass's
//! `unblock_input`/`do_pending_window_change` boundary. Geometry readers
//! (`frame-native-width` `src/frame.c:4381-4395`, `frame-text-width`
//! `:4475-4481`, `frame-total-cols` `:4461-4472`, `frame-pixel-width`,
//! `window-text-height`/`window-text-width` in `lisp/window.el`) are pure
//! field readers, and `adjust_frame_size`'s hook decision reads the committed
//! `FRAME_PIXEL_WIDTH`/`FRAME_PIXEL_HEIGHT` (`src/frame.c:831-832`,
//! `:927-1027`) before any hook call reads events.
//!
//! The port enforces that shape by AST inspection:
//!
//! 1. `Context::read_host_configure_observations` is crate-private to
//!    `neovm-eval` (never `pub`), so no other crate can call it.
//! 2. Every direct caller of it is an allowed event-point function in
//!    `neovm-eval` (`keyboard.rs` wait/read/service operations and
//!    `redisplay_hooks.rs`'s pass boundary).
//! 3. The public event-point wrappers (`await_dispatched_resize_ack`,
//!    `wait_for_pending_resize_events`,
//!    `read_host_configure_events_for_frame_creation`) have an exact
//!    `(file, fn)` allowlist; no geometry reader or `adjust_frame_size`
//!    decision may call them.
//! 4. A negative self-test feeds the same checker a geometry reader calling
//!    the adoption seam (and a `pub` exposure of it) and requires it to fail;
//!    a positive control passes.

use syn::visit::{self, Visit};
use syn::{ExprCall, ExprMethodCall, ImplItemFn, ItemFn};

use super::architecture_production_source_roots::production_source_files;

const ADOPTION_FN: &str = "read_host_configure_observations";

/// Public wrappers that reach the crate-private adoption seam.
const EVENT_POINT_WRAPPERS: &[&str] = &[
    ADOPTION_FN,
    "await_dispatched_resize_ack",
    "wait_for_pending_resize_events",
    "read_host_configure_events_for_frame_creation",
];

const KEYBOARD: &str = "neovm-eval/src/emacs_core/runtime/eval/keyboard.rs";
const REDISPLAY: &str = "neovm-eval/src/emacs_core/runtime/eval/redisplay_hooks.rs";
const FRAME: &str = "neovm-display/src/emacs_core/display/frame/mod.rs";
const WINDOW_CMDS: &str = "neovm-display/src/emacs_core/display/window_cmds/mod.rs";

/// Exact `(file, fn)` allowlist for callers of the adoption seam itself.
const ALLOWED_ADOPTION_CALLERS: &[(&str, &str)] = &[
    (KEYBOARD, "await_dispatched_resize_ack"),
    (KEYBOARD, "wait_for_pending_resize_events"),
    (KEYBOARD, "read_host_configure_events_for_frame_creation"),
    (
        KEYBOARD,
        "service_wait_request_special_input_events_with_idle_policy",
    ),
    (KEYBOARD, "read_char_event_with_timeout_policy_inner"),
    (REDISPLAY, "run"),
];

/// Exact `(wrapper, file, fn)` allowlist for the public event-point wrappers.
const ALLOWED_WRAPPER_CALLERS: &[(&str, &str, &str)] = &[
    (
        "await_dispatched_resize_ack",
        FRAME,
        "wait_for_live_gui_resize_after_request",
    ),
    (
        "wait_for_pending_resize_events",
        FRAME,
        "wait_for_live_gui_fullscreen_after_request",
    ),
    (
        "read_host_configure_events_for_frame_creation",
        WINDOW_CMDS,
        "builtin_x_create_frame",
    ),
];

/// Reader / decision names that must never reach the adoption seam.
fn is_geometry_reader_or_resize_decision(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "builtin_frame_native_",
        "builtin_frame_text_",
        "builtin_frame_total_",
        "builtin_frame_pixel_",
        "builtin_window_text_",
        "builtin_window_body_",
        "builtin_window_total_",
        "live_frame_native_",
        "live_frame_text_",
        "frame_native_",
        "frame_text_",
        "frame_total_",
        "window_text_",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || matches!(
            name,
            "builtin_frame_width"
                | "builtin_frame_height"
                | "request_live_gui_frame_resize_and_keep_pending"
        )
}

#[derive(Default)]
struct CallCollector {
    calls: Vec<String>,
}

impl<'ast> Visit<'ast> for CallCollector {
    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let syn::Expr::Path(path) = &*node.func
            && let Some(segment) = path.path.segments.last()
        {
            self.calls.push(segment.ident.to_string());
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        self.calls.push(node.method.to_string());
        visit::visit_expr_method_call(self, node);
    }
}

struct FnVisitor<'a> {
    relative: &'a str,
    violations: Vec<String>,
    adoption_definition_count: usize,
    adoption_definition_visibilities: Vec<String>,
}

impl<'a> FnVisitor<'a> {
    fn check_fn(&mut self, name: &str, block: &syn::Block) {
        let mut collector = CallCollector::default();
        collector.visit_block(block);
        for called in &collector.calls {
            if called == ADOPTION_FN && name == ADOPTION_FN {
                // A recursive call never happens; keep the definition check separate.
                continue;
            }
            if called == ADOPTION_FN {
                if !ALLOWED_ADOPTION_CALLERS
                    .iter()
                    .any(|(file, function)| *file == self.relative && *function == name)
                {
                    self.violations.push(format!(
                        "{}:{name}: calls `{ADOPTION_FN}` outside the GNU event-point owners",
                        self.relative
                    ));
                }
            }
            if is_geometry_reader_or_resize_decision(name)
                && EVENT_POINT_WRAPPERS.contains(&called.as_str())
            {
                self.violations.push(format!(
                    "{}:{name}: geometry reader / adjust_frame_size decision reaches the adoption seam via `{called}`",
                    self.relative
                ));
            }
            if let Some((_, file, function)) = ALLOWED_WRAPPER_CALLERS
                .iter()
                .find(|(wrapper, _, _)| *wrapper == called)
                && (*file != self.relative || *function != name)
            {
                self.violations.push(format!(
                    "{}:{name}: calls event-point wrapper `{called}` outside its sanctioned owner ({file}:{function})",
                    self.relative
                ));
            }
        }
    }
}

impl<'ast> Visit<'ast> for FnVisitor<'_> {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let name = node.sig.ident.to_string();
        if name == ADOPTION_FN {
            self.adoption_definition_count += 1;
            let visibility = format!("{:?}", node.vis);
            self.adoption_definition_visibilities.push(visibility);
        }
        self.check_fn(&name, &node.block);
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        let name = node.sig.ident.to_string();
        if name == ADOPTION_FN {
            self.adoption_definition_count += 1;
            let visibility = format!("{:?}", node.vis);
            self.adoption_definition_visibilities.push(visibility);
        }
        self.check_fn(&name, &node.block);
        visit::visit_impl_item_fn(self, node);
    }
}

fn check_source(relative: &str, source: &str) -> Vec<String> {
    let parsed =
        syn::parse_file(source).unwrap_or_else(|error| panic!("parse {relative}: {error}"));
    let mut visitor = FnVisitor {
        relative,
        violations: Vec::new(),
        adoption_definition_count: 0,
        adoption_definition_visibilities: Vec::new(),
    };
    visitor.visit_file(&parsed);
    if visitor.adoption_definition_count > 0 {
        for visibility in &visitor.adoption_definition_visibilities {
            if visibility.contains("Public") || visibility == "Inherited" {
                // `Inherited` is private to the defining impl module; only the
                // `pub` exposure is forbidden. `Public` prints as `Public(...)`.
                if visibility.contains("Public") {
                    visitor.violations.push(format!(
                        "{relative}: `{ADOPTION_FN}` must stay crate-private to neovm-eval, found {visibility}"
                    ));
                }
            }
        }
    }
    visitor.violations
}

#[test]
fn configure_notify_adoption_is_reached_only_from_gnu_event_points() {
    let files = production_source_files();
    assert!(
        files.len() > 500,
        "the scan found only {} source files; check the production source roots",
        files.len()
    );
    let mut violations = Vec::new();
    let mut definitions = 0usize;
    for file in &files {
        if file.is_test_path() {
            continue;
        }
        let relative = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.path.display()));
        let parsed =
            syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {relative}: {error}"));
        let mut visitor = FnVisitor {
            relative: &relative,
            violations: Vec::new(),
            adoption_definition_count: 0,
            adoption_definition_visibilities: Vec::new(),
        };
        visitor.visit_file(&parsed);
        definitions += visitor.adoption_definition_count;
        if visitor.adoption_definition_count > 0 {
            let expected = relative == KEYBOARD;
            assert!(
                expected,
                "{relative}: `{ADOPTION_FN}` must be defined once in neovm-eval keyboard.rs"
            );
            for visibility in &visitor.adoption_definition_visibilities {
                if visibility.contains("Public") {
                    visitor.violations.push(format!(
                        "{relative}: `{ADOPTION_FN}` must stay crate-private to neovm-eval, found {visibility}"
                    ));
                }
            }
        }
        violations.extend(visitor.violations);
    }
    assert_eq!(
        definitions, 1,
        "expected exactly one `{ADOPTION_FN}` definition (neovm-eval keyboard.rs), found {definitions}"
    );
    assert!(
        violations.is_empty(),
        "GNU processes ConfigureNotify only at X event points (`XTread_socket` from `x_wait_for_event` / `gobble_input` / redisplay's unblock boundary); geometry readers and adjust_frame_size's decision must stay pure:\n{}",
        violations.join("\n")
    );
}

#[test]
fn self_test_rejects_reader_and_public_exposure_and_accepts_event_point_owner() {
    // Negative: a geometry reader reaching the crate-private seam.
    let bad_reader = r#"
        fn builtin_frame_native_width(eval: &mut Context) -> i64 {
            let _ = eval.read_host_configure_observations();
            0
        }
    "#;
    let violations = check_source(FRAME, bad_reader);
    assert!(
        violations
            .iter()
            .any(|line| line.contains("builtin_frame_native_width")
                && line.contains("geometry reader / adjust_frame_size decision")),
        "reader reaching the seam must fail: {violations:?}"
    );

    // Negative: adjust_frame_size's hook decision reaching a public wrapper.
    let bad_decision = r#"
        pub(crate) fn request_live_gui_frame_resize_and_keep_pending(eval: &mut Context) {
            let _ = eval.wait_for_pending_resize_events(std::time::Duration::ZERO);
        }
    "#;
    let violations = check_source(FRAME, bad_decision);
    assert!(
        violations.iter().any(|line| line
            .contains("request_live_gui_frame_resize_and_keep_pending")
            && line.contains("geometry reader / adjust_frame_size decision")),
        "adjust_frame_size decision reaching a wrapper must fail: {violations:?}"
    );

    // Negative: public exposure of the crate-private seam.
    let bad_public = r#"
        impl Context {
            pub fn read_host_configure_observations(&mut self) -> HostConfigureAdoption { todo!() }
        }
    "#;
    let violations = check_source(KEYBOARD, bad_public);
    assert!(
        violations
            .iter()
            .any(|line| line.contains("must stay crate-private")),
        "public exposure must fail: {violations:?}"
    );

    // Negative: a non-event-point function in another module calling the seam.
    let bad_caller = r#"
        fn query_window_layout_scope(ctx: &mut Context) {
            let _ = ctx.read_host_configure_observations();
        }
    "#;
    let violations = check_source("neovm-display/src/window/display.rs", bad_caller);
    assert!(
        violations
            .iter()
            .any(|line| line.contains("outside the GNU event-point owners")),
        "unsanctioned caller must fail: {violations:?}"
    );

    // Positive: the sanctioned event-point wait owner.
    let good_owner = r#"
        impl Context {
            pub fn await_dispatched_resize_ack(&mut self, fid: FrameId, request_id: GuiResizeRequestId, deadline: Instant) {
                let _ = self.read_host_configure_observations();
            }
        }
    "#;
    let violations = check_source(KEYBOARD, good_owner);
    assert!(
        violations.is_empty(),
        "sanctioned event-point owner must pass: {violations:?}"
    );
}
