#!/usr/bin/env bash
# Fail-closed proof for the publication lint.
#
# A scratch crate (outside the workspace) contains every direct publication
# shape the lint must reject, plus one call that carries the site-level
# #[expect]. Clippy must reject exactly the unmarked shapes. A second scratch
# crate proves that a stale #[expect] is an error, so the committed inventory
# cannot drift.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

cp "$root/clippy.toml" "$scratch/clippy.toml"

write_manifest() {
  local dir=$1 name=$2
  mkdir -p "$dir/src"
  cat >"$dir/Cargo.toml" <<EOF
[package]
name = "$name"
version = "0.0.0"
edition = "2024"

[workspace]
EOF
}

write_manifest "$scratch/shapes" publication-lint-shapes
cat >"$scratch/shapes/src/lib.rs" <<'EOF'
#![allow(dead_code, unused_variables, unused_imports)]

use std::fs;
use std::io;
use std::path::Path;

fn shape_qualified_write() {
    std::fs::write(Path::new("dest"), b"x").unwrap();
}

fn shape_imported_write() {
    fs::write(Path::new("dest"), b"x").unwrap();
}

fn shape_module_alias() {
    use std::fs as modfs;
    modfs::write(Path::new("dest"), b"x").unwrap();
}

fn shape_grouped_module_alias() {
    use std::{
        fs as gfs,
    };
    gfs::rename(Path::new("a"), Path::new("dest")).unwrap();
}

fn shape_file_alias() {
    use std::fs::File as Fh;
    Fh::create(Path::new("dest")).unwrap();
}

fn shape_qualified_rename() {
    std::fs::rename(Path::new("a"), Path::new("dest")).unwrap();
}

fn shape_qualified_copy() {
    std::fs::copy(Path::new("src"), Path::new("dest")).unwrap();
}

fn shape_file_create() {
    std::fs::File::create(Path::new("dest")).unwrap();
}

fn shape_file_create_new() {
    std::fs::File::create_new(Path::new("dest")).unwrap();
}

fn shape_options_chain() {
    std::fs::OpenOptions::new()
        .write(true)
        .open(Path::new("dest"))
        .unwrap();
}

fn shape_bound_options_builder() {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    options.open(Path::new("dest")).unwrap();
}

fn shape_typed_function_item() {
    let rename = std::fs::rename::<&Path, &Path>;
    rename(Path::new("a"), Path::new("dest")).unwrap();
}

fn shape_bare_function_value() {
    let rename = std::fs::rename;
    rename(Path::new("a"), Path::new("dest")).unwrap();
}

fn shape_temp_dir_ready_file() {
    std::fs::write(std::env::temp_dir().join("ready"), b"x").unwrap();
}

fn shape_attempt_identifier() {
    std::fs::write(std::env::temp_dir().join("attempt"), b"x").unwrap();
}

fn shape_macro_body() {
    macro_rules! publish_body {
        ($path:expr) => {
            std::fs::write($path, b"m")
        };
    }
    publish_body!(Path::new("dest")).unwrap();
}

fn shape_function_value_argument() {
    fn take_value(
        operation: fn(&'static Path, &'static Path) -> io::Result<()>,
        from: &'static Path,
        to: &'static Path,
    ) {
        let _ = operation(from, to);
    }
    take_value(
        std::fs::rename::<&'static Path, &'static Path>,
        Path::new("a"),
        Path::new("dest"),
    );
}

fn shape_expected_suppression() {
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture: the site-level expectation must suppress exactly this call"
    )]
    std::fs::write(Path::new("dest"), b"x").unwrap();
}

EOF

set +e
(
  cd "$scratch/shapes"
  CARGO_TARGET_DIR="$scratch/shapes/target" cargo clippy --quiet --message-format=json -- \
    -A clippy::all -D clippy::disallowed_methods -D clippy::disallowed_types \
    -D unfulfilled_lint_expectations
) >"$scratch/shapes.json" 2>"$scratch/shapes.err"
status=$?
set -e

if [ "$status" -eq 0 ]; then
  echo "publication lint accepted direct publication shapes" >&2
  cat "$scratch/shapes.err" >&2
  exit 1
fi

python3 -I - "$scratch/shapes.json" "$scratch/shapes/src/lib.rs" <<'PY'
import json
import re
import sys

reported = set()
for raw in open(sys.argv[1], errors="replace"):
    try:
        message = json.loads(raw)
    except json.JSONDecodeError:
        continue
    if message.get("reason") != "compiler-message":
        continue
    body = message["message"]
    code = body.get("code") or {}
    if code.get("code") != "clippy::disallowed_methods":
        continue
    for span in body.get("spans", []):
        if span.get("is_primary"):
            reported.add(span["line_start"])
            break

ranges = {}
current = None
start = 0
for number, line in enumerate(open(sys.argv[2], encoding="utf-8"), start=1):
    match = re.match(r"fn (shape_[a-z_]+)\(\)", line)
    if match:
        current = match.group(1)
        start = number
    elif current is not None and line.startswith("}"):
        ranges[current] = (start, number)
        current = None

hit = {name for name, (lo, hi) in ranges.items() if any(lo <= line <= hi for line in reported)}
expected = set(ranges) - {"shape_expected_suppression"}
missing = expected - hit
extra = hit & {"shape_expected_suppression"}
if missing:
    print(f"shapes not rejected: {sorted(missing)}", file=sys.stderr)
if extra:
    print("the site-level expectation did not suppress its call", file=sys.stderr)
if len(reported) != len(expected):
    print(
        f"publication lint reported {len(reported)} calls for {len(expected)} shapes",
        file=sys.stderr,
    )
if missing or extra or len(reported) != len(expected):
    sys.exit(1)
PY

# A committed #[expect] that matches nothing must fail the build.
write_manifest "$scratch/stale" publication-lint-stale
cat >"$scratch/stale/src/lib.rs" <<'EOF'
fn stale() {
    #[expect(clippy::disallowed_methods, reason = "stale: no call follows")]
    let value = 1;
    let _ = value;
}
EOF
set +e
(
  cd "$scratch/stale"
  CARGO_TARGET_DIR="$scratch/stale/target" cargo clippy --quiet -- \
    -A clippy::all -D clippy::disallowed_methods -D unfulfilled_lint_expectations
) >"$scratch/stale.out" 2>&1
stale_status=$?
set -e
if [ "$stale_status" -eq 0 ]; then
  echo "a stale publication-lint expectation was accepted" >&2
  cat "$scratch/stale.out" >&2
  exit 1
fi
if ! grep -Eq "unfulfilled[-_]lint[-_]expectations" "$scratch/stale.out"; then
  echo "the stale expectation failed for the wrong reason" >&2
  cat "$scratch/stale.out" >&2
  exit 1
fi

echo "publication lint rejects every direct publication shape and a stale expectation"

# An expectation on a `fn` (or an `impl`) is fulfilled by ANY one call inside
# it, so a second publication call is hidden. The source checker must reject
# that form; a statement-level expectation must be accepted.
write_manifest "$scratch/expect-fn" publication-lint-expect-fn
cat >"$scratch/expect-fn/src/lib.rs" <<'EOF'
use std::fs;
use std::path::Path;

#[expect(
    clippy::disallowed_methods,
    reason = "fixture: a fn-level expectation is not a site-level inventory"
)]
fn two_writes() {
    fs::write(Path::new("debug.log"), b"x").unwrap();
    fs::write(Path::new("manifest.json"), b"x").unwrap();
}
EOF
set +e
python3 -I "$root/scripts/ci/check-publication-expects.py" "$scratch/expect-fn" \
  >"$scratch/expect-fn.out" 2>&1
fn_expect_status=$?
set -e
if [ "$fn_expect_status" -eq 0 ]; then
  echo "a fn-level expectation passed the site-level checker" >&2
  cat "$scratch/expect-fn.out" >&2
  exit 1
fi
if ! grep -q 'attached to a `fn` item' "$scratch/expect-fn.out"; then
  echo "the fn-level expectation failed for the wrong reason" >&2
  cat "$scratch/expect-fn.out" >&2
  exit 1
fi

write_manifest "$scratch/expect-impl" publication-lint-expect-impl
mkdir -p "$scratch/expect-impl/src"
cat >"$scratch/expect-impl/src/lib.rs" <<'EOF'
use std::fs;
use std::path::Path;

struct Holder;

#[expect(
    clippy::disallowed_methods,
    reason = "fixture: an impl-level expectation is not a site-level inventory"
)]
impl Holder {
    fn write(&self) {
        fs::write(Path::new("debug.log"), b"x").unwrap();
    }
}
EOF
set +e
python3 -I "$root/scripts/ci/check-publication-expects.py" "$scratch/expect-impl" \
  >"$scratch/expect-impl.out" 2>&1
impl_expect_status=$?
set -e
if [ "$impl_expect_status" -eq 0 ]; then
  echo "an impl-level expectation passed the site-level checker" >&2
  cat "$scratch/expect-impl.out" >&2
  exit 1
fi

write_manifest "$scratch/expect-stmt" publication-lint-expect-stmt
cat >"$scratch/expect-stmt/src/lib.rs" <<'EOF'
use std::fs;
use std::path::Path;

fn one_write() {
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture: a statement-level expectation is the approved form"
    )]
    fs::write(Path::new("debug.log"), b"x").unwrap();
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "fixture: a test module")]
mod tests {
    fn scratch_write() {
        std::fs::write("scratch", b"x").unwrap();
    }
}
EOF
set +e
python3 -I "$root/scripts/ci/check-publication-expects.py" "$scratch/expect-stmt" \
  >"$scratch/expect-stmt.out" 2>&1
stmt_expect_status=$?
set -e
if [ "$stmt_expect_status" -ne 0 ]; then
  echo "a statement- and module-level expectation was rejected" >&2
  cat "$scratch/expect-stmt.out" >&2
  exit 1
fi

echo "publication expectations are site-level: fn and impl expectations are rejected"

# The committed tree must satisfy the same rule.
python3 -I "$root/scripts/ci/check-publication-expects.py" "$root/crates"
