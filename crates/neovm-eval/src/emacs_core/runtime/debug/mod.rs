//! Debugger and help system.
//!
//! LOST WIRING: this debugger/help port has no production dispatch yet; the
//! describe-*/debugger subrs are not wired, and only its own unit tests drive
//! it. Keep the items crate-visible and allow the dead surface until that
//! wiring lands (narrowing them further, or cfg-gating the file module,
//! breaks the layout guard's out-of-line-test rule).
#![allow(dead_code)]
//!
//! Implements:
//! - Backtrace frames and stack introspection
//! - describe-function, describe-variable
//! - Debug-on-entry and breakpoint state
//! - Breakpoints and stepping
//! - Apropos searching
//! - Doc string storage and retrieval

use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use std::collections::{HashMap, HashSet};

use neovm_value::heap_types::LispString;

use super::builtins::plain_str_to_lisp_string;
use super::print::{diagnostic_repr, print_value};
use neovm_value::intern::{SymId, intern, lookup_interned, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType};

// ---------------------------------------------------------------------------
// Argument validation helpers (local to this module)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Backtrace
// ---------------------------------------------------------------------------

/// A single stack frame in a backtrace.
#[derive(Clone, Debug)]
pub(crate) struct BacktraceFrame {
    /// Lisp function object for this frame, matching GNU backtrace entries.
    pub function: Value,
    /// Arguments passed to the function.
    pub args: Vec<Value>,
    /// Source file (if known).
    pub file: Option<LispString>,
    /// Source line (if known).
    pub line: Option<usize>,
    /// Whether this is a special form (e.g. `if`, `let`).
    pub is_special_form: bool,
}

/// A collection of backtrace frames representing the call stack.
#[derive(Clone, Debug)]
pub(crate) struct Backtrace {
    frames: Vec<BacktraceFrame>,
    max_depth: usize,
}

impl Default for Backtrace {
    fn default() -> Self {
        Self::new()
    }
}

impl Backtrace {
    /// Create a new empty backtrace with the default max depth.
    pub fn new() -> Self {
        Self {
            frames: Vec::new(),
            max_depth: 100,
        }
    }

    /// Create a backtrace with a custom max depth.
    pub(crate) fn with_max_depth(max_depth: usize) -> Self {
        Self {
            frames: Vec::new(),
            max_depth,
        }
    }

    /// Push a frame onto the backtrace.  Silently drops frames beyond max depth.
    pub fn push(&mut self, frame: BacktraceFrame) {
        if self.frames.len() < self.max_depth {
            self.frames.push(frame);
        }
    }

    /// Pop the most recent frame.
    pub fn pop(&mut self) -> Option<BacktraceFrame> {
        self.frames.pop()
    }

    /// Current depth (number of frames).
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Format the backtrace as a human-readable string, most recent frame first.
    ///
    /// This is the same policy as every live diagnostic backtrace renderer:
    /// [`BacktraceByteBudget`] with 20 frames, 4 arguments, 40 characters per
    /// name/argument, and 4096 bytes of accumulated text.
    pub fn format(&self) -> String {
        use crate::emacs_core::print::backtrace_budget::{
            BacktraceByteBudget, FRAME_ELLIPSIS, MAX_ARGS, MAX_FRAMES, cap_backtrace_text,
        };
        if self.frames.is_empty() {
            return "  (no backtrace)\n".to_string();
        }
        let mut budget = BacktraceByteBudget::new();
        let mut lines: Vec<String> = Vec::new();
        // Print newest frame first (like Emacs *Backtrace* buffer).
        for (index, frame) in self.frames.iter().rev().enumerate() {
            if index >= MAX_FRAMES {
                if budget.try_line(FRAME_ELLIPSIS) {
                    lines.push(FRAME_ELLIPSIS.to_string());
                }
                break;
            }
            let function = cap_backtrace_text(&diagnostic_repr(&frame.function).to_string());
            let args_str = frame
                .args
                .iter()
                .take(MAX_ARGS)
                .map(|arg| cap_backtrace_text(&diagnostic_repr(arg).to_string()))
                .collect::<Vec<_>>()
                .join(" ");
            let more = if frame.args.len() > MAX_ARGS {
                " ..."
            } else {
                ""
            };
            let loc = match (&frame.file, frame.line) {
                (Some(f), Some(l)) => format!(" [{}:{}]", debug_text(f), l),
                (Some(f), None) => format!(" [{}]", debug_text(f)),
                _ => String::new(),
            };
            let marker = if frame.is_special_form { "*" } else { "" };
            let line = if args_str.is_empty() {
                format!("  {marker}({function}){loc}")
            } else {
                format!("  {marker}({function} {args_str}{more}){loc}")
            };
            if !budget.try_line(&line) {
                if budget.try_line(FRAME_ELLIPSIS) {
                    lines.push(FRAME_ELLIPSIS.to_string());
                }
                break;
            }
            lines.push(line);
        }
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }

    /// Remove all frames.
    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

// ---------------------------------------------------------------------------
// DebugAction
// ---------------------------------------------------------------------------

/// What the debugger should do when triggered.
#[derive(Clone, Debug)]
pub(crate) enum DebugAction {
    /// Continue execution normally.
    Continue,
    /// Step into the next form.
    Step,
    /// Step over the next form (evaluate it, then stop).
    Next,
    /// Finish the current function and stop at caller.
    Finish,
    /// Abort evaluation entirely.
    Quit,
    /// Evaluate an expression string in the current context.
    #[allow(dead_code)] // carried for the pending debugger subr wiring (test-only module).
    Eval(LispString),
}

// ---------------------------------------------------------------------------
// Breakpoint
// ---------------------------------------------------------------------------

/// A breakpoint set on a function.
#[derive(Clone, Debug)]
pub(crate) struct Breakpoint {
    /// Unique identifier.
    pub id: usize,
    /// The function this breakpoint is set on.
    pub function: SymId,
    /// Whether the breakpoint is currently enabled.
    pub enabled: bool,
    /// Optional condition expression (source string).
    pub condition: Option<LispString>,
    /// Number of times this breakpoint has been hit.
    pub(crate) hit_count: usize,
}

// ---------------------------------------------------------------------------
// DebugState
// ---------------------------------------------------------------------------

/// Central debug/introspection state for the evaluator.
pub(crate) struct DebugState {
    /// Whether the debugger is currently active (stopped at a breakpoint/error).
    pub active: bool,
    /// Set of function names that should trigger the debugger on entry.
    pub(crate) debug_on_entry: HashSet<SymId>,
    /// Whether we are in single-step mode.
    pub stepping: bool,
    /// The current backtrace (populated during evaluation).
    pub(crate) current_backtrace: Backtrace,
    /// All breakpoints.
    pub breakpoints: Vec<Breakpoint>,
    /// Next breakpoint id.
    next_bp_id: usize,
}

impl Default for DebugState {
    fn default() -> Self {
        Self::new()
    }
}

fn debug_text(text: &LispString) -> String {
    // Issue #131: debugger display text renders the string's Emacs bytes
    // faithfully rather than via the retired in-Unicode storage sentinels.
    neovm_value::emacs_char::to_utf8_lossy(text.as_bytes())
}

impl DebugState {
    /// Create a new debugger session state with entry/breakpoint tracking.
    ///
    /// Error/quit signal policy lives in the shared condition dispatcher in
    /// `eval.rs`, mirroring GNU Emacs's `eval.c` split.
    pub fn new() -> Self {
        Self {
            active: false,
            debug_on_entry: HashSet::new(),
            stepping: false,
            current_backtrace: Backtrace::new(),
            breakpoints: Vec::new(),
            next_bp_id: 1,
        }
    }

    /// Check whether the debugger should be entered when `function` is called.
    pub(crate) fn should_debug_on_entry(&self, function: &str) -> bool {
        lookup_interned(function).is_some_and(|symbol| self.should_debug_on_entry_symbol(symbol))
    }

    pub(crate) fn should_debug_on_entry_symbol(&self, function: SymId) -> bool {
        if self.debug_on_entry.contains(&function) {
            return true;
        }
        self.breakpoints
            .iter()
            .any(|bp| bp.enabled && bp.function == function)
    }

    /// Mark a function for debug-on-entry.
    pub(crate) fn add_debug_on_entry(&mut self, function: &str) {
        self.add_debug_on_entry_symbol(intern(function));
    }

    pub(crate) fn add_debug_on_entry_symbol(&mut self, function: SymId) {
        self.debug_on_entry.insert(function);
    }

    /// Remove a function from debug-on-entry.
    pub(crate) fn remove_debug_on_entry(&mut self, function: &str) {
        if let Some(symbol) = lookup_interned(function) {
            self.remove_debug_on_entry_symbol(symbol);
        }
    }

    pub(crate) fn remove_debug_on_entry_symbol(&mut self, function: SymId) {
        self.debug_on_entry.remove(&function);
    }

    /// Add a breakpoint on a function.  Returns the breakpoint id.
    pub(crate) fn add_breakpoint(&mut self, function: &str) -> usize {
        self.add_breakpoint_symbol(intern(function))
    }

    pub(crate) fn add_breakpoint_symbol(&mut self, function: SymId) -> usize {
        let id = self.next_bp_id;
        self.next_bp_id += 1;
        self.breakpoints.push(Breakpoint {
            id,
            function,
            enabled: true,
            condition: None,
            hit_count: 0,
        });
        id
    }

    /// Add a breakpoint with a condition expression.  Returns the breakpoint id.
    pub(crate) fn add_conditional_breakpoint(&mut self, function: &str, condition: &str) -> usize {
        self.add_conditional_breakpoint_symbol(intern(function), condition)
    }

    pub(crate) fn add_conditional_breakpoint_symbol(
        &mut self,
        function: SymId,
        condition: &str,
    ) -> usize {
        let id = self.next_bp_id;
        self.next_bp_id += 1;
        self.breakpoints.push(Breakpoint {
            id,
            function,
            enabled: true,
            condition: Some(plain_str_to_lisp_string(condition, true)),
            hit_count: 0,
        });
        id
    }

    /// Remove a breakpoint by id.  Returns true if found and removed.
    pub(crate) fn remove_breakpoint(&mut self, id: usize) -> bool {
        let before = self.breakpoints.len();
        self.breakpoints.retain(|bp| bp.id != id);
        self.breakpoints.len() < before
    }

    /// Toggle a breakpoint's enabled state.  Returns true if the breakpoint was found.
    pub(crate) fn toggle_breakpoint(&mut self, id: usize) -> bool {
        for bp in &mut self.breakpoints {
            if bp.id == id {
                bp.enabled = !bp.enabled;
                return true;
            }
        }
        false
    }

    /// Record a breakpoint hit (increment hit_count).
    pub(crate) fn record_breakpoint_hit(&mut self, function: &str) {
        if let Some(symbol) = lookup_interned(function) {
            self.record_breakpoint_hit_symbol(symbol);
        }
    }

    pub(crate) fn record_breakpoint_hit_symbol(&mut self, function: SymId) {
        for bp in &mut self.breakpoints {
            if bp.enabled && bp.function == function {
                bp.hit_count += 1;
            }
        }
    }

    /// List all breakpoints.
    pub(crate) fn list_breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }
}

// ---------------------------------------------------------------------------
// DocStore
// ---------------------------------------------------------------------------

/// Storage for documentation strings (function and variable docs).
pub(crate) struct DocStore {
    function_docs: HashMap<SymId, LispString>,
    variable_docs: HashMap<SymId, LispString>,
}

impl Default for DocStore {
    fn default() -> Self {
        Self::new()
    }
}

impl DocStore {
    /// Create a new empty doc store.
    pub fn new() -> Self {
        Self {
            function_docs: HashMap::new(),
            variable_docs: HashMap::new(),
        }
    }

    /// Set the documentation string for a function.
    pub(crate) fn set_function_doc(&mut self, name: &str, doc: &str) {
        self.set_function_doc_symbol(intern(name), plain_str_to_lisp_string(doc, true));
    }

    pub(crate) fn set_function_doc_symbol(&mut self, name: SymId, doc: LispString) {
        self.function_docs.insert(name, doc);
    }

    /// Set the documentation string for a variable.
    pub(crate) fn set_variable_doc(&mut self, name: &str, doc: &str) {
        self.set_variable_doc_symbol(intern(name), plain_str_to_lisp_string(doc, true));
    }

    pub(crate) fn set_variable_doc_symbol(&mut self, name: SymId, doc: LispString) {
        self.variable_docs.insert(name, doc);
    }

    /// Get the documentation string for a function.
    pub(crate) fn get_function_doc(&self, name: &str) -> Option<String> {
        let symbol = lookup_interned(name)?;
        self.get_function_doc_symbol(symbol)
    }

    pub(crate) fn get_function_doc_symbol(&self, name: SymId) -> Option<String> {
        self.function_docs
            .get(&name)
            .map(|s| neovm_value::emacs_char::to_utf8_lossy(s.as_bytes()))
    }

    /// Get the documentation string for a variable.
    pub(crate) fn get_variable_doc(&self, name: &str) -> Option<String> {
        let symbol = lookup_interned(name)?;
        self.get_variable_doc_symbol(symbol)
    }

    pub(crate) fn get_variable_doc_symbol(&self, name: SymId) -> Option<String> {
        self.variable_docs
            .get(&name)
            .map(|s| neovm_value::emacs_char::to_utf8_lossy(s.as_bytes()))
    }

    /// Search for symbols whose names contain `pattern` (case-insensitive substring).
    /// Returns a vec of (name, has_function_doc, has_variable_doc).
    pub fn apropos(&self, pattern: &str) -> Vec<(String, bool, bool)> {
        let pattern_lower = pattern.to_lowercase();
        let mut seen: HashMap<String, (bool, bool)> = HashMap::new();

        for &name in self.function_docs.keys() {
            let name = resolve_sym(name);
            if name.to_lowercase().contains(&pattern_lower) {
                let entry = seen.entry(name.to_string()).or_insert((false, false));
                entry.0 = true;
            }
        }
        for &name in self.variable_docs.keys() {
            let name = resolve_sym(name);
            if name.to_lowercase().contains(&pattern_lower) {
                let entry = seen.entry(name.to_string()).or_insert((false, false));
                entry.1 = true;
            }
        }

        let mut results: Vec<(String, bool, bool)> = seen
            .into_iter()
            .map(|(name, (has_func, has_var))| (name, has_func, has_var))
            .collect();
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results
    }

    /// Return all function names that have documentation, sorted.
    pub(crate) fn all_documented_functions(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .function_docs
            .keys()
            .map(|name| resolve_sym(*name).to_string())
            .collect();
        names.sort();
        names
    }

    /// Return all variable names that have documentation, sorted.
    pub(crate) fn all_documented_variables(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .variable_docs
            .keys()
            .map(|name| resolve_sym(*name).to_string())
            .collect();
        names.sort();
        names
    }

    /// Remove documentation for a function.
    pub(crate) fn remove_function_doc(&mut self, name: &str) -> bool {
        lookup_interned(name).is_some_and(|symbol| self.function_docs.remove(&symbol).is_some())
    }

    /// Remove documentation for a variable.
    pub(crate) fn remove_variable_doc(&mut self, name: &str) -> bool {
        lookup_interned(name).is_some_and(|symbol| self.variable_docs.remove(&symbol).is_some())
    }
}

// ---------------------------------------------------------------------------
// HelpFormatter
// ---------------------------------------------------------------------------

/// Formats help buffer content (describe-function, describe-variable, etc.).
pub(crate) struct HelpFormatter;

impl HelpFormatter {
    /// Format a `describe-function` help string.
    pub(crate) fn describe_function(
        name: &str,
        value: &Value,
        doc: Option<&str>,
    ) -> crate::emacs_core::print::LispPrinted {
        let mut out = String::new();

        let kind = match value.kind() {
            ValueKind::Veclike(VecLikeType::Lambda) => {
                if value.closure_env().flatten().is_some() {
                    "a Lisp closure"
                } else {
                    "a Lisp function"
                }
            }
            ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => "a built-in function",
            ValueKind::Veclike(VecLikeType::Macro) => "a Lisp macro",
            ValueKind::Veclike(VecLikeType::ByteCode) => "a compiled Lisp function",
            _ => "a Lisp function",
        };

        out.push_str(&format!("{} is {}.\n\n", name, kind));

        // Signature
        match value.kind() {
            ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
                if let Some(params) = value.closure_params() {
                    let params = format_param_list(params);
                    out.push_str(&format!("({}{})\n", name, params));
                }
            }
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                if let Some(bc) = value.get_bytecode_data() {
                    let params = match bc.params() {
                        crate::emacs_core::bytecode::FunctionParams::Named(params) => {
                            format_param_list(params)
                        }
                        crate::emacs_core::bytecode::FunctionParams::Stack(template) => {
                            format!(" {}", template.raw())
                        }
                        crate::emacs_core::bytecode::FunctionParams::Dynamic(args) => {
                            let printed = print_value(&args.value());
                            if args.value().is_nil() {
                                String::new()
                            } else if let Some(formals) = printed
                                .as_lisp_text()
                                .strip_prefix('(')
                                .and_then(|text| text.strip_suffix(')'))
                            {
                                format!(" {formals}")
                            } else {
                                format!(" {}", printed.as_lisp_text())
                            }
                        }
                    };
                    out.push_str(&format!("({}{})\n", name, params));
                }
            }
            ValueKind::Subr(id) => {
                out.push_str(&format!("({} &rest ARGS)\n", resolve_sym(id)));
            }
            ValueKind::Veclike(VecLikeType::Subr) => {
                let id = value.as_subr_id().unwrap();
                out.push_str(&format!("({} &rest ARGS)\n", resolve_sym(id)));
            }
            _ => {
                out.push_str(&format!("({})\n", name));
            }
        }

        // Docstring from LambdaData
        let inline_doc_owned = match value.kind() {
            ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
                value
                    .closure_docstring()
                    .flatten()
                    .map(|doc| neovm_value::emacs_char::to_utf8_lossy(doc.as_bytes()))
            }
            _ => None,
        };
        let inline_doc = inline_doc_owned.as_deref();

        // Prefer the docstore doc, fall back to inline
        let doc_text = doc.or(inline_doc);

        if let Some(d) = doc_text {
            out.push('\n');
            out.push_str(d);
            if !d.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str("\nNot documented.\n");
        }

        crate::emacs_core::print::LispPrinted::from_printer(out)
    }

    /// Format a `describe-variable` help string.
    pub(crate) fn describe_variable(
        name: &str,
        value: &Value,
        doc: Option<&str>,
    ) -> crate::emacs_core::print::LispPrinted {
        let mut out = String::new();

        let printed = print_value(value);
        out.push_str(&format!("{}'s value is {}\n", name, printed.as_lisp_text()));

        if let Some(d) = doc {
            out.push_str("\nDocumentation:\n");
            out.push_str(d);
            if !d.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str("\nNot documented.\n");
        }

        crate::emacs_core::print::LispPrinted::from_printer(out)
    }

    /// Format a `describe-key` help string.
    pub(crate) fn describe_key(key: &str, binding: &str, doc: Option<&str>) -> String {
        let mut out = String::new();

        out.push_str(&format!("{} runs the command {}\n", key, binding));

        if let Some(d) = doc {
            out.push('\n');
            out.push_str(d);
            if !d.ends_with('\n') {
                out.push('\n');
            }
        }

        out
    }

    /// Format an apropos result listing.
    pub(crate) fn format_apropos(entries: &[(String, bool, bool)]) -> String {
        if entries.is_empty() {
            return "No matches.\n".to_string();
        }
        let mut out = String::new();
        for (name, has_func, has_var) in entries {
            let mut kinds = Vec::new();
            if *has_func {
                kinds.push("Function");
            }
            if *has_var {
                kinds.push("Variable");
            }
            out.push_str(&format!("{}\n  {}\n", name, kinds.join(", ")));
        }
        out
    }
}

/// Format a parameter list for display in help output.
fn format_param_list(params: &neovm_value::value::LambdaParams) -> String {
    let mut parts = Vec::new();
    for p in &params.required {
        parts.push(resolve_sym(*p).to_uppercase());
    }
    if !params.optional.is_empty() {
        parts.push("&optional".to_string());
        for p in &params.optional {
            parts.push(resolve_sym(*p).to_uppercase());
        }
    }
    if let Some(rest) = params.rest {
        parts.push("&rest".to_string());
        parts.push(resolve_sym(rest).to_uppercase());
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {}", parts.join(" "))
    }
}

// ---------------------------------------------------------------------------
// Built-in helper function
// ---------------------------------------------------------------------------

// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/debug_test.rs"]
mod tests;
