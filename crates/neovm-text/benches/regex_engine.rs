//! Regexp engine benchmarks, without the editor around it.
//!
//! ```sh
//! cargo bench -p neovm-text --features regex-bench --bench regex_engine
//! # one pattern, one direction
//! cargo bench -p neovm-text --features regex-bench --bench regex_engine -- backward/blank-line
//! ```
//!
//! Every search walks the same Emacs Lisp source from end to end and visits
//! every match. Before a pattern is timed its matches are compared with a
//! reference that tries each position in turn, so a fast wrong answer fails.

use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use neovm_text::regex_bench::{BenchPattern, Span};

const SOURCE: &str = "../../lisp/simple.el";

const PATTERNS: &[(&str, &str)] = &[
    ("literal", "save-excursion"),
    ("literal-miss", "zzqqxx"),
    (
        "keywords",
        "(\\(defun\\|defvar\\|defmacro\\|defcustom\\|defconst\\|defsubst\\|defgroup\\|defface\\|define-minor-mode\\|cl-defun\\)[ \t]",
    ),
    (
        "defun-name",
        r"^(def\(?:un\|var\|custom\)\s-+\(\(?:\sw\|\s_\)+\)",
    ),
    ("number", r"[0-9]+\.[0-9]+"),
    ("string-literal", r#""\(?:[^"\]\|\\.\)*""#),
    ("comment", r";;+ \(.*\)$"),
    ("blank-line", "^[ \t]*$"),
    ("word-class", r"\(\sw+\)-\(\sw+\)"),
    ("symbol-boundary", r"\_<\(?:let\*?\|when\|unless\)\_>"),
    ("backreference", r"\([a-z]+\) \1"),
];

fn source() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SOURCE);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn is_boundary(text: &[u8], at: usize) -> bool {
    text.get(at).is_none_or(|byte| byte & 0xC0 != 0x80)
}

/// Visit every match from the start of the text to its end.
fn walk_forward(
    text: &[u8],
    mut search: impl FnMut(usize) -> Option<Span>,
    mut visit: impl FnMut(Span),
) {
    let mut at = 0;
    while at <= text.len() {
        let Some((start, end)) = search(at) else {
            break;
        };
        assert!(
            start >= at && end >= start && end <= text.len(),
            "forward match ({start}, {end}) out of bounds for start {at}..={}",
            text.len()
        );
        visit((start, end));
        at = if end > start { end } else { end + 1 };
        while !is_boundary(text, at) {
            at += 1;
        }
    }
}

/// Visit every match from the end of the text to its start.
fn walk_backward(
    text: &[u8],
    mut search: impl FnMut(usize) -> Option<Span>,
    mut visit: impl FnMut(Span),
) {
    let mut at = text.len();
    while let Some((start, end)) = search(at) {
        assert!(
            start <= end && end <= at,
            "backward match ({start}, {end}) out of bounds for limit {at}"
        );
        visit((start, end));
        if start == 0 {
            break;
        }
        if end > start {
            assert!(
                start < at,
                "non-empty backward match ({start}, {end}) did not advance from {at}"
            );
            at = start;
        } else {
            at = start - 1;
            while !is_boundary(text, at) {
                at -= 1;
            }
        }
    }
}

fn reference_forward(pattern: &BenchPattern, text: &[u8], start: usize) -> Option<Span> {
    (start..=text.len())
        .filter(|&at| is_boundary(text, at))
        .find_map(|at| Some((at, pattern.match_at(text, at, text.len())?)))
}

fn reference_backward(pattern: &BenchPattern, text: &[u8], start: usize) -> Option<Span> {
    (0..=start)
        .rev()
        .filter(|&at| is_boundary(text, at))
        .find_map(|at| Some((at, pattern.match_at(text, at, start)?)))
}

fn checksum(walk: impl FnOnce(&mut dyn FnMut(Span))) -> u64 {
    let mut sum = 0u64;
    walk(&mut |(start, end)| {
        sum = sum
            .wrapping_mul(31)
            .wrapping_add((start * 7 + end) as u64 + 1);
    });
    sum
}

fn bench_forward(c: &mut Criterion) {
    let text = source();
    let mut group = c.benchmark_group("regex/forward");
    group.throughput(Throughput::Bytes(text.len() as u64));
    for &(name, regexp) in PATTERNS {
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let pattern = BenchPattern::compile(regexp, false);
            let plain = pattern.unsealed();
            let run = || {
                checksum(|visit| walk_forward(&text, |at| pattern.search_forward(&text, at), visit))
            };
            let expected = checksum(|visit| {
                walk_forward(&text, |at| reference_forward(&plain, &text, at), visit);
            });
            assert_eq!(run(), expected, "{name}: forward matches");
            b.iter(|| black_box(run()));
        });
    }
    group.finish();
}

fn bench_backward(c: &mut Criterion) {
    let text = source();
    let mut group = c.benchmark_group("regex/backward");
    group.throughput(Throughput::Bytes(text.len() as u64));
    for &(name, regexp) in PATTERNS {
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let pattern = BenchPattern::compile(regexp, false);
            let plain = pattern.unsealed();
            let run = || {
                checksum(|visit| {
                    walk_backward(&text, |at| pattern.search_backward(&text, at), visit);
                })
            };
            let expected = checksum(|visit| {
                walk_backward(&text, |at| reference_backward(&plain, &text, at), visit);
            });
            assert_eq!(run(), expected, "{name}: backward matches");
            b.iter(|| black_box(run()));
        });
    }
    group.finish();
}

/// The gap sits in the middle, as after an edit there.
fn bench_forward_split(c: &mut Criterion) {
    let text = source();
    let mut middle = text.len() / 2;
    while !is_boundary(&text, middle) {
        middle += 1;
    }
    let halves = text.split_at(middle);
    let mut group = c.benchmark_group("regex/forward-split");
    group.throughput(Throughput::Bytes(text.len() as u64));
    for &(name, regexp) in PATTERNS {
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let pattern = BenchPattern::compile(regexp, false);
            let plain = pattern.unsealed();
            let run = || {
                checksum(|visit| {
                    walk_forward(&text, |at| pattern.search_forward_split(halves, at), visit);
                })
            };
            let expected = checksum(|visit| {
                walk_forward(&text, |at| reference_forward(&plain, &text, at), visit);
            });
            assert_eq!(run(), expected, "{name}: split forward matches");
            b.iter(|| black_box(run()));
        });
    }
    group.finish();
}

/// One attempt per line start: mostly misses, as in indentation code.
fn bench_looking_at(c: &mut Criterion) {
    let text = source();
    let starts: Vec<usize> = std::iter::once(0)
        .chain(memchr::memchr_iter(b'\n', &text).map(|at| at + 1))
        .collect();
    let mut group = c.benchmark_group("regex/looking-at");
    group.throughput(Throughput::Elements(starts.len() as u64));
    for &(name, regexp) in PATTERNS {
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let pattern = BenchPattern::compile(regexp, false);
            let plain = pattern.unsealed();
            let verify = |pat: &BenchPattern| {
                checksum(|visit| {
                    for &at in &starts {
                        if let Some(end) = pat.match_at(&text, at, text.len()) {
                            visit((at, end));
                        }
                    }
                })
            };
            assert_eq!(
                verify(&pattern),
                verify(&plain),
                "{name}: looking-at matches"
            );
            b.iter(|| {
                let hits = starts
                    .iter()
                    .filter(|&&at| pattern.match_at(&text, at, text.len()).is_some());
                black_box(hits.count())
            });
        });
    }
    group.finish();
}

fn bench_compile(c: &mut Criterion) {
    let mut group = c.benchmark_group("regex/compile");
    for &(name, regexp) in PATTERNS {
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            b.iter(|| black_box(BenchPattern::compile(black_box(regexp), false)));
        });
    }
    group.finish();
}

/// Fifty-five rows: short windows keep a full run under two minutes.
fn config() -> Criterion {
    Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(200))
        .measurement_time(Duration::from_millis(700))
}

criterion_group! {
    name = benches;
    config = config();
    targets =
        bench_forward,
        bench_backward,
        bench_forward_split,
        bench_looking_at,
        bench_compile,
}
criterion_main!(benches);
