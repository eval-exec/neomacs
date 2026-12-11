//! GitHub #975: logging an interactive closure must stay bounded.
//!
//! The command is an anonymous lexical closure that captures an 80-level
//! shared vector DAG, the same shape that makes `print_value` (GNU `prin1`,
//! `print-circle` nil) expand as a tree. `-batch` never enters the interactive
//! command loop, so this row drives `recursive_edit_inner` with F9 queued in
//! `unread-command-events`. A test subscriber records DEBUG and then INFO,
//! which is the gate `RUST_LOG=debug` / `RUST_LOG=info` opens.
//!
//! The parent kills the child if rendering does not finish. Reverting the log
//! call sites puts `print_value` back on that path, the child does not return,
//! and this test fails.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::emacs_core::eval::Context;
use crate::emacs_core::keyboard::CommandLoopHost;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use crate::window::DisplayFrameManagerExt;
use neovm_value::error::EvalResult;
use neovm_value::intern::intern;
use neovm_value::value::{Value, ValueKind, VecLikeType};

const CHILD_ENV: &str = "NEOMACS_CLOSURE_LOG_CHILD";
const MARKER_ENV: &str = "NEOMACS_CLOSURE_LOG_MARKER";
const READY_ENV: &str = "NEOMACS_CLOSURE_LOG_READY";
const REPORT_ENV: &str = "NEOMACS_CLOSURE_LOG_REPORT";
const TEST_NAME: &str = "closure_command_log_stays_bounded_at_debug_and_info";
const MARKER_TEXT: &str = "f9 handler ran\n";
const COMMAND_BUDGET: Duration = Duration::from_secs(8);

#[test]
fn closure_command_log_stays_bounded_at_debug_and_info() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_child));
        match result {
            Ok(()) => std::process::exit(0),
            Err(payload) => {
                let message = panic_message(&payload);
                if let Ok(path) = std::env::var(REPORT_ENV) {
                    let _ = std::fs::write(path, &message);
                }
                eprintln!("{message}");
                std::process::exit(1);
            }
        }
    }
    run_parent();
}

fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
        })
        .unwrap_or_else(|| "child panicked".to_string())
}

fn run_parent() {
    let dir = std::env::temp_dir().join(format!(
        "neomacs-closure-log-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("closure-log temp dir");
    let ready = dir.join("ready");
    let report = dir.join("report");
    let marker = dir.join("marker");
    let (exact, filter) = test_filter();
    let mut command = std::process::Command::new(std::env::current_exe().expect("test executable"));
    if exact {
        command.arg("--exact");
    }
    command
        .arg(&filter)
        .arg("--test-threads=1")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .env(MARKER_ENV, &marker)
        .env(READY_ENV, &ready)
        .env(REPORT_ENV, &report)
        .env("NEOMACS_RUNTIME_ROOT", runtime_root_for_child())
        .env_remove("RUST_LOG");
    let mut guard = KillOnDrop(Some(command.spawn().expect("spawn closure-log child")));

    let ready_deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if ready.exists() {
            break;
        }
        let status = guard
            .0
            .as_mut()
            .expect("child")
            .try_wait()
            .expect("poll child");
        if let Some(status) = status {
            let report_text = std::fs::read_to_string(&report).unwrap_or_default();
            panic!(
                "closure-log child exited before the command loop was ready: {status}\n{report_text}"
            );
        }
        if Instant::now() > ready_deadline {
            panic!("closure-log child did not finish startup within 180s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let command_deadline = Instant::now() + COMMAND_BUDGET;
    let status = loop {
        let status = guard
            .0
            .as_mut()
            .expect("child")
            .try_wait()
            .expect("poll child");
        if let Some(status) = status {
            break status;
        }
        if Instant::now() > command_deadline {
            panic!(
                "closure-log render exceeded {}s after startup; the binding log is unbounded",
                COMMAND_BUDGET.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    guard.0.take();
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    assert!(
        status.success(),
        "closure-log child failed: {status}\n{report_text}"
    );
    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(marker_text, MARKER_TEXT);
    let _ = std::fs::remove_dir_all(&dir);
}

struct KillOnDrop(Option<std::process::Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A preflight scratch worktree has no generated `lisp/` tree. Bootstrap
/// reads `NEOMACS_RUNTIME_ROOT`, so point the child at the nearest ancestor
/// that already has `lisp/` and `etc/`.
fn runtime_root_for_child() -> PathBuf {
    if let Some(root) = std::env::var_os("NEOMACS_RUNTIME_ROOT") {
        let path = PathBuf::from(root);
        if is_runtime_root(&path) {
            return path;
        }
    }
    let mut starts = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    starts.push(PathBuf::from(env!("CARGO_WORKSPACE_DIR")));
    for start in starts {
        let mut dir = Some(start.as_path());
        while let Some(candidate) = dir {
            if is_runtime_root(candidate) {
                return candidate.to_path_buf();
            }
            dir = candidate.parent();
        }
    }
    panic!("closure-log test could not find a runtime root with lisp/ and etc/");
}

fn is_runtime_root(path: &Path) -> bool {
    path.join("lisp/emacs-lisp/cl-loaddefs.el").is_file() && path.join("etc").is_dir()
}

fn test_filter() -> (bool, String) {
    match std::thread::current().name() {
        Some(name) if name.contains(TEST_NAME) => (true, name.to_string()),
        _ => (false, TEST_NAME.to_string()),
    }
}

fn run_child() {
    let marker = PathBuf::from(std::env::var(MARKER_ENV).expect("marker path"));
    let ready = PathBuf::from(std::env::var(READY_ENV).expect("ready path"));
    let marker_lisp = marker.to_str().expect("marker path is utf-8").to_string();
    assert!(
        !marker_lisp.contains('"') && !marker_lisp.contains('\\'),
        "marker path must be a plain elisp string: {marker_lisp}"
    );

    let mut ev = command_context();
    ev.register_subr(SubrSpec::new(
        "neo-stop-closure-log-test",
        NativeFn::ContextVec(stop_closure_log_test),
        SubrArity::new(0, Some(0)),
    ));
    let command = build_closure(&mut ev, &marker_lisp);
    assert!(
        matches!(command.kind(), ValueKind::Veclike(VecLikeType::Lambda)),
        "F9 must be bound to the anonymous closure"
    );
    assert_eq!(
        crate::emacs_core::print::diagnostic_repr(&command).to_string(),
        "#<closure>"
    );
    let subr = ev.eval_str("(symbol-function 'cons)").expect("cons subr");
    let subr_repr = crate::emacs_core::print::diagnostic_repr(&subr).to_string();
    assert!(
        subr_repr.starts_with("#<subr ") && subr_repr.ends_with('>') && subr_repr.len() < 64,
        "subr log form must be a short identity, got {subr_repr}"
    );

    let global_map = ev.eval_str("global-map").expect("global-map");
    let f9 = Value::from_sym_id(intern("f9"));
    crate::emacs_core::keymap::list_keymap_define_seq(
        global_map,
        &[f9],
        command,
        neovm_value::tagged::SymbolMode::Bare,
    )
    .expect("bind F9 to the closure");

    std::fs::write(&ready, "ready").expect("publish ready");

    run_phase(&mut ev, command, f9, &marker, tracing::Level::DEBUG, true);
    run_phase(&mut ev, command, f9, &marker, tracing::Level::INFO, false);
    // Skip the evaluator drop. The parent is on a short timer so a stuck
    // printer is killed, and process exit reclaims the context.
    std::mem::forget(ev);
}

fn command_context() -> Context {
    let mut ev = crate::test_utils::runtime_startup_context();
    let scratch = ev.edit.buffers.create_buffer("*closure-log*");
    ev.edit.buffers.set_current(scratch);
    let frame = ev.frame_manager_mut().create_frame("F1", 80, 24, scratch);
    assert!(
        ev.frame_manager_mut().select_frame(frame),
        "command loop needs a selected frame"
    );
    ev
}

fn stop_closure_log_test(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    assert!(args.is_empty(), "stop helper takes no arguments");
    ctx.command_loop_mut().running = false;
    Ok(Value::NIL)
}

fn build_closure(ev: &mut Context, marker: &str) -> Value {
    let source = format!(
        r#"(eval '(let ((node (vector 'leaf)))
             (dotimes (_ 80)
               (setq node (vector node node)))
             (let ((captured node))
               (lambda ()
                 (interactive)
                 (with-temp-file "{marker}"
                   (insert "f9 handler ran\n"))
                 (neo-stop-closure-log-test)
                 (and captured nil))))
          t)"#
    );
    ev.eval_str(&source).expect("build the capturing closure")
}

fn run_phase(
    ev: &mut Context,
    command: Value,
    f9: Value,
    marker: &Path,
    level: tracing::Level,
    require_binding_line: bool,
) {
    let _ = std::fs::remove_file(marker);
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let capture = RecordingSubscriber {
        max: level,
        lines: Arc::clone(&lines),
    };
    let phase = format!("{level:?}");
    tracing::subscriber::with_default(capture, || {
        let started = Instant::now();
        let rendered = <Context as CommandLoopHost>::command_value_for_log(command);
        let render_elapsed = started.elapsed();
        assert_eq!(rendered, "#<closure>", "{phase} command log");
        assert!(
            render_elapsed < Duration::from_millis(200),
            "{phase} command_value_for_log took {render_elapsed:?}"
        );

        ev.command_loop_mut().unread_event(f9);
        ev.command_loop_mut().running = true;
        let started = Instant::now();
        ev.recursive_edit_inner()
            .expect("F9 closure should run and stop the command loop");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "{phase} command loop took {elapsed:?}"
        );
    });
    let marker_text = std::fs::read_to_string(marker).unwrap_or_default();
    assert_eq!(marker_text, MARKER_TEXT, "{phase} marker");
    let logged = lines.lock().expect("log lines").clone();
    assert_log_bounded(&logged, &phase, require_binding_line);
}

fn assert_log_bounded(lines: &[String], phase: &str, require_binding_line: bool) {
    let mut bytes = 0usize;
    let mut saw_closure = false;
    let mut saw_binding = false;
    for line in lines {
        bytes = bytes.saturating_add(line.len());
        assert!(
            line.len() <= 8_192,
            "{phase} log line is {} bytes",
            line.len()
        );
        if line.contains("#<closure>") {
            saw_closure = true;
        }
        if line.contains("read_key_sequence: binding=") {
            saw_binding = true;
            assert!(
                line.contains("#<closure>"),
                "{phase} binding log walked the closure: {line}"
            );
            assert!(
                line.len() < 500,
                "{phase} binding log is {} bytes: {line}",
                line.len()
            );
        }
    }
    assert!(bytes <= 1_048_576, "{phase} captured log is {bytes} bytes");
    assert!(
        saw_closure,
        "{phase} log never rendered the closure identity: {lines:?}"
    );
    if require_binding_line {
        assert!(
            saw_binding,
            "{phase} missing read_key_sequence binding log: {lines:?}"
        );
    }
}

struct RecordingSubscriber {
    max: tracing::Level,
    lines: Arc<Mutex<Vec<String>>>,
}

struct FieldVisitor<'a> {
    line: &'a mut String,
}

impl tracing::field::Visit for FieldVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = write!(self.line, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for RecordingSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= self.max
    }

    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(self.max.into())
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::span::Id::from_u64(id.max(1))
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = format!("{}", event.metadata().level());
        event.record(&mut FieldVisitor { line: &mut line });
        if let Ok(mut lines) = self.lines.lock() {
            lines.push(line);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}
