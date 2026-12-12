//! Budgets for the log renderer: child caps, per-subtree ellipsis, and the
//! debug-on-error signal line at the default log level.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use neovm_value::error::SignalData;
use neovm_value::intern::intern;
use neovm_value::value::Value;

fn arm_heap() {
    // Printing consults the lifecycle table. The unit harness publishes it
    // and arms the fallback heap. Dropping the proof leaves both in place.
    let _harness = crate::test_utils::unit_harness();
}

fn shared_vector_dag(depth: usize) -> Value {
    let mut node = Value::vector(vec![Value::symbol("leaf")]);
    for _ in 0..depth {
        node = Value::vector(vec![node, node]);
    }
    node
}

fn balanced(text: &str) -> bool {
    let mut depth = 0i32;
    for byte in text.bytes() {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

#[test]
fn depth_ellipsis_keeps_later_siblings_and_brackets() {
    arm_heap();
    let inner = Value::list(vec![Value::fixnum(4), Value::fixnum(5)]);
    let third = Value::list(vec![Value::fixnum(3), inner]);
    let second = Value::list(vec![Value::fixnum(2), third]);
    let outer = Value::list(vec![Value::fixnum(1), second, Value::fixnum(6)]);
    let rendered = super::diagnostic_repr(&outer).to_string();
    assert!(
        rendered.contains("..."),
        "deep tail should be cut: {rendered}"
    );
    assert!(
        rendered.contains('6'),
        "a sibling after the deep tail should remain: {rendered}"
    );
    assert!(balanced(&rendered), "brackets should close: {rendered}");
}

#[test]
fn wide_vector_and_long_string_stay_within_the_budget() {
    arm_heap();
    let wide = Value::vector((0..20_000).map(Value::fixnum).collect());
    let started = Instant::now();
    let rendered = super::diagnostic_repr(&wide).to_string();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 50,
        "wide vector took {elapsed:?}: {rendered}"
    );
    assert!(rendered.contains("..."), "wide vector: {rendered}");
    assert!(
        rendered.len() < 500,
        "wide vector is {} bytes",
        rendered.len()
    );

    let long = Value::string("a".repeat(2_000_000));
    let started = Instant::now();
    let rendered = super::diagnostic_repr(&long).to_string();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 50,
        "long string took {elapsed:?} ({} bytes)",
        rendered.len()
    );
    assert!(
        rendered.len() < 500,
        "long string is {} bytes",
        rendered.len()
    );
    assert!(rendered.contains("..."), "long string: {rendered}");
}

struct RecordingSubscriber {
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
        event.record(&mut FieldVisitor { line: &mut line });
        if let Ok(mut lines) = self.lines.lock() {
            lines.push(line);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn debug_on_error_dag_log_stays_bounded_at_warn() {
    arm_heap();
    let dag = shared_vector_dag(40);
    let sig = SignalData::new(intern("error"), Vec::new(), Some(dag), false);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let started = Instant::now();
    tracing::subscriber::with_default(
        RecordingSubscriber {
            lines: Arc::clone(&lines),
        },
        || {
            tracing::error!(
                "entering Lisp debugger for signal: {}",
                super::diagnostic_signal_data(&sig)
            );
        },
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 200,
        "debug-on-error render took {elapsed:?}"
    );
    let logged = lines.lock().expect("log lines");
    assert!(!logged.is_empty(), "WARN subscriber should record error!");
    for line in logged.iter() {
        assert!(
            line.len() < 8_192,
            "debug-on-error log line is {} bytes",
            line.len()
        );
        assert!(
            line.contains("error"),
            "signal log should name the condition: {line}"
        );
    }
}

#[test]
fn diagnostic_text_property_prefix_caps_empty_intervals_too() {
    arm_heap();
    let mut table = neovm_value::value::text_props::TextPropertyTable::new();
    // 40 alternating empty and non-empty intervals (80 intervals total):
    // intervals_prefix(9) must stop after 9 intervals, empty or not, instead
    // of walking all 80 looking for 9 non-empty runs.
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    for i in 0..40usize {
        let start = i * 2 + 1;
        table.put_property_in_char_range(
            neovm_value::value::positions::CharRange::new(
                neovm_value::value::positions::CharPos0::new(start),
                neovm_value::value::positions::CharPos0::new(start + 1),
            ),
            face,
            bold,
        );
    }
    let all = table.intervals_snapshot();
    assert_eq!(all.len(), 40);
    let prefix = table.intervals_prefix(9);
    assert!(
        prefix.len() <= 5,
        "counting empty intervals inside 9 runs should return at most 5 non-empty runs, got {}",
        prefix.len()
    );
}
