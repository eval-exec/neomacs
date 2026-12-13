#!/usr/bin/env python3
"""Reject item-level publication-lint expectations.

An `#[expect(clippy::disallowed_methods)]` on a `fn` (or an `impl`) is
fulfilled by ANY one hit inside it, so every other publication call in that
function is silenced. The approved form is a statement- or expression-level
expectation, or a typed non-publishing helper from
`neomacs-atomic-publish::non_publishing`.

Module-level expectations (`#[expect] mod tests`, a file-level `#![expect]` at
column 0) stay allowed for test modules: their whole body is test stimulus, and
they are listed in the pull request's inventory. An inner `#![expect]` inside a
function body is not distinguishable from a module's in the source text, so it
is rejected outright (keep it at column 0 or move it onto the `mod` item).

Usage: check-publication-expects.py [ROOT ...]
"""
import re
import sys
from pathlib import Path

LINTS = ("clippy::disallowed_methods", "clippy::disallowed_types")

ITEM = re.compile(
    r"^(?:pub(?:\([^)]*\))?\s+)?"
    r"(?:(?:default|const|async|unsafe|extern(?:\s+\"[^\"]*\")?)\s+)*"
    r"(fn|impl)\b"
)
ATTRIBUTE_START = re.compile(r"^\s*#\[")
INNER_ATTRIBUTE_START = re.compile(r"^#!\[")
OUTER_EXPECT_START = re.compile(r"^(\s*)#\[expect\(")
INNER_EXPECT_START = re.compile(r"^(\s*)#!\[expect\(")


def attribute_block(lines, start):
    """Return (end_index, text) for the attribute starting at `start`."""
    depth = 0
    text = []
    for index in range(start, len(lines)):
        line = lines[index]
        text.append(line)
        depth += line.count("[") - line.count("]")
        if depth <= 0:
            return index, "\n".join(text)
    return len(lines) - 1, "\n".join(text)


def next_code_line(lines, start):
    index = start
    while index < len(lines):
        stripped = lines[index].strip()
        if not stripped or stripped.startswith("//"):
            index += 1
            continue
        if ATTRIBUTE_START.match(lines[index]) or INNER_ATTRIBUTE_START.match(lines[index]):
            index, _ = attribute_block(lines, index)
            index += 1
            continue
        return index, stripped
    return len(lines), ""


def scan(path):
    lines = path.read_text(encoding="utf-8", errors="replace").split("\n")
    problems = []
    index = 0
    while index < len(lines):
        outer = OUTER_EXPECT_START.match(lines[index])
        inner = INNER_EXPECT_START.match(lines[index])
        if not outer and not inner:
            index += 1
            continue
        end, text = attribute_block(lines, index)
        if not any(lint in text for lint in LINTS):
            index = end + 1
            continue
        if inner:
            if inner.group(1):
                problems.append(
                    (
                        index + 1,
                        "inner #![expect] must be at column 0 (a function-body inner "
                        "expectation is not distinguishable from a module's)",
                    )
                )
            index = end + 1
            continue
        code_index, code = next_code_line(lines, end + 1)
        if not code:
            problems.append((index + 1, "expectation is not attached to an item or statement"))
            index = end + 1
            continue
        item = ITEM.match(code)
        if item:
            problems.append(
                (
                    index + 1,
                    f"expectation is attached to a `{item.group(1)}` item; "
                    "put it on the statement or expression it covers",
                )
            )
        index = max(end + 1, code_index)
    return problems


def main(argv):
    roots = [Path(arg) for arg in argv[1:]] or [Path("crates")]
    failures = []
    for root in roots:
        for path in sorted(root.rglob("*.rs")):
            if "target" in path.parts:
                continue
            for line, message in scan(path):
                failures.append(f"{path}:{line}: {message}")
    if failures:
        print("publication expectations are not site-level:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    print("publication expectations are site-level (no fn/impl expectations)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
