//! GitHub #975: a command-loop error log must not print the signal data.
//!
//! F9 is `(signal 'error (list "boom" DAG))` where DAG is an 80-level shared
//! vector, with a regexp string in `debug-ignored-errors`.
//! `command-error-function` writes a marker and does not print its data
//! argument. We exercise BOTH:
//! - no tracing subscriber installed (proves lazy skip before severity/render),
//! - a default `WARN`-level subscriber installed (proves `capture_command_loop_diagnostic`,
//!   `command_error_severity`, `diagnostic_command_message`, and
//!   `diagnostic_signal_data` stay bounded when `ERROR` logging is active).
//!
//! GNU `cmd_error_internal` only calls `command-error-function`; that run is UNATTESTED.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::emacs_core::eval::Context;
use crate::emacs_core::keyboard::CommandLoopHost;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use crate::window::DisplayFrameManagerExt;
use neovm_value::error::EvalResult;
use neovm_value::intern::intern;
use neovm_value::value::Value;

const CHILD_ENV: &str = "NEOMACS_COMMAND_ERROR_LOG_CHILD";
const MARKER_ENV: &str = "NEOMACS_COMMAND_ERROR_LOG_MARKER";
const READY_ENV: &str = "NEOMACS_COMMAND_ERROR_LOG_READY";
const REPORT_ENV: &str = "NEOMACS_COMMAND_ERROR_LOG_REPORT";
const TEST_NAME: &str = "command_error_log_stays_bounded_without_a_subscriber";
const MARKER_TEXT: &str = "error hook ran\n";
const COMMAND_BUDGET: Duration = Duration::from_secs(8);

#[test]
fn command_error_log_stays_bounded_without_a_subscriber() {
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
    let scratch = neomacs_test_env::TestScratchDir::new("command-error-log")
        .expect("command-error-log scratch");
    let ready = scratch.path().join("ready");
    let report = scratch.path().join("report");
    let marker = scratch.path().join("marker");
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
    let mut guard = KillOnDrop(Some(
        command.spawn().expect("spawn command-error-log child"),
    ));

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
                "command-error-log child exited before the command loop was ready: {status}\n{report_text}"
            );
        }
        if Instant::now() > ready_deadline {
            panic!("command-error-log child did not finish startup within 180s");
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
                "command-error-log exceeded {}s after startup; the capture printed the signal data",
                COMMAND_BUDGET.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    guard.0.take();
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    assert!(
        status.success(),
        "command-error-log child failed: {status}\n{report_text}"
    );
    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(marker_text, format!("{MARKER_TEXT}{MARKER_TEXT}"));
    drop(scratch);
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

fn runtime_root_for_child() -> PathBuf {
    if let Some(root) = std::env::var_os("NEOMACS_RUNTIME_ROOT") {
        let path = PathBuf::from(&root);
        if is_runtime_root(&path) {
            return path;
        }
        panic!(
            "NEOMACS_RUNTIME_ROOT={root:?} has no lisp/emacs-lisp/cl-loaddefs.el and etc/. \
             This test does not search parent checkouts."
        );
    }
    let workspace = PathBuf::from(env!("CARGO_WORKSPACE_DIR"));
    if is_runtime_root(&workspace) {
        return workspace;
    }
    panic!(
        "command-error-log test needs a generated Lisp tree at {} \
         (lisp/emacs-lisp/cl-loaddefs.el and etc/). Run `cargo xtask fresh-build` \
         in this worktree, or set NEOMACS_RUNTIME_ROOT. This test does not search \
         parent checkouts.",
        workspace.display()
    );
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

struct WarnRecorder {
    lines: Arc<Mutex<Vec<String>>>,
}

struct LineVisitor<'a> {
    line: &'a mut String,
}

impl tracing::field::Visit for LineVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = write!(self.line, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for WarnRecorder {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(tracing::Level::WARN.into())
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = event.metadata().target().to_string();
        event.record(&mut LineVisitor { line: &mut line });
        if let Ok(mut lines) = self.lines.lock() {
            lines.push(line);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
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
        "neo-stop-command-error-log-test",
        NativeFn::ContextVec(stop_command_error_log_test),
        SubrArity::new(0, Some(0)),
    ));
    let hook = format!(
        r#"(progn
             (setq debug-ignored-errors (cons "^Nothing at" debug-ignored-errors))
             (setq command-error-function
                   (lambda (_data _context _caller)
                     (write-region "{MARKER_TEXT}" nil "{marker_lisp}" 'append 'silent)
                     (neo-stop-command-error-log-test))))"#
    );
    ev.eval_str(&hook).expect("install command-error-function");
    let command = ev
        .eval_str(
            r#"(lambda ()
                 (interactive)
                 (let ((node (vector 'leaf)))
                   (dotimes (_ 80)
                     (setq node (vector node node)))
                   (signal 'error (list "boom" node))))"#,
        )
        .expect("build the signaling command");
    let global_map = ev.eval_str("global-map").expect("global-map");
    let f9 = Value::from_sym_id(intern("f9"));
    crate::emacs_core::keymap::list_keymap_define_seq(
        global_map,
        &[f9],
        command,
        neovm_value::tagged::SymbolMode::Bare,
    )
    .expect("bind F9");

    std::fs::write(&ready, "ready").expect("publish ready");

    // Pass 1: no tracing subscriber installed (lazy skip).
    ev.command_loop_mut().unread_event(f9);
    ev.command_loop_mut().running = true;
    let started = Instant::now();
    ev.recursive_edit_inner()
        .expect("F9 should signal, the hook should stop the loop");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "command loop without subscriber took {elapsed:?}"
    );

    // Pass 2: default WARN-level subscriber installed (ERROR log active,
    // `debug-ignored-errors` contains a regexp string).
    let lines = Arc::new(Mutex::new(Vec::new()));
    tracing::subscriber::with_default(
        WarnRecorder {
            lines: Arc::clone(&lines),
        },
        || {
            ev.command_loop_mut().unread_event(f9);
            ev.command_loop_mut().running = true;
            let started = Instant::now();
            ev.recursive_edit_inner()
                .expect("F9 with WARN subscriber should signal and stay bounded");
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_secs(2),
                "command loop with WARN subscriber took {elapsed:?}"
            );
        },
    );
    let logged = lines.lock().expect("recorded log lines");
    assert!(
        logged
            .iter()
            .any(|line| line.contains("command_loop") && line.contains("Command loop condition:")),
        "expected bounded command-loop ERROR event under WARN subscriber, got: {logged:?}"
    );
    for line in logged.iter() {
        assert!(
            line.len() < 8_192,
            "command-loop error log line is {} bytes",
            line.len()
        );
    }

    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(marker_text, format!("{MARKER_TEXT}{MARKER_TEXT}"));
    std::mem::forget(ev);
}

fn command_context() -> Context {
    let mut ev = crate::test_utils::runtime_startup_context();
    let scratch = ev.edit.buffers.create_buffer("*command-error-log*");
    ev.edit.buffers.set_current(scratch);
    let frame = ev.frame_manager_mut().create_frame("F1", 80, 24, scratch);
    assert!(
        ev.frame_manager_mut().select_frame(frame),
        "command loop needs a selected frame"
    );
    ev
}

fn stop_command_error_log_test(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    assert!(args.is_empty(), "stop helper takes no arguments");
    ctx.command_loop_mut().running = false;
    Ok(Value::NIL)
}
