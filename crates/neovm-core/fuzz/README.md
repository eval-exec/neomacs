# NeoVM regexp fuzzing

This independent Cargo workspace keeps nightly-only libFuzzer dependencies out
of NeoVM's production workspace. All three targets call the same typed
differential checker as the deterministic `neovm-core` smoke and regression
tests. The implementation belongs to `neovm-text::fuzz_support`, enabled by
the nondefault `fuzzing` feature; this workspace depends directly on the text
crate, so pure regexp fuzzing does not build the evaluator and frontends.
`neovm-core` retains its typed compatibility re-export for existing tests.

Run a target from the repository root:

```sh
cargo +nightly fuzz run regex_pike_vm --fuzz-dir crates/neovm-core/fuzz
cargo +nightly fuzz run regex_search_optimizations --fuzz-dir crates/neovm-core/fuzz
cargo +nightly fuzz run regex_existence_dfa --fuzz-dir crates/neovm-core/fuzz
```

Bound a local or CI run with libFuzzer options after `--`:

```sh
cargo +nightly fuzz run regex_pike_vm --fuzz-dir crates/neovm-core/fuzz -- \
  -max_total_time=300 -max_len=512 -timeout=10
```

`regex_pike_vm` compares the pure backtracker with the eligible Pike VM for
anchored matching and forward/backward search. The backtracker leg stops
after the production failure-stack budget (`BACKTRACK_STEP_BUDGET`, 8000
pops) for the whole operation. Past that budget the case is
`backtracker-budget-exceeded`: the Pike VM still runs, and the target does
not fail. Keep libFuzzer's `-timeout=10` on this target. That timeout is
what reports a slow or stuck Pike VM. It is not a backtracker limit. The
known slow class is adjacent `.*` blocks (`.*2?.*.*2?.*0?` plus a short
tail). Under sanitizers and debug assertions the unbounded backtracker took
about 36 seconds; unsanitized it was a few hundred milliseconds, and the
Pike VM was microseconds. GNU's backtracker is polynomial on the same class
(about 3.2 seconds for a 118-byte run of `A`). Do not raise `-timeout` to
hide a Pike VM regression.
`regex_search_optimizations`
compares exhaustive candidate scanning with production fastmap and prefilter
skips, for forward and backward search, with the lazily built scanners
forced even on short texts. Each case searches a multibyte or a unibyte text
(`unibyte_target`). Search and DFA cases normalize multibyte text to valid
internal text, as every Lisp string and buffer holds. Pike cases retain raw
bytes for the engine comparison; malformed internal text may have no exact
GNU Lisp representation. Check that text and offsets are representable before
comparing a case with GNU. Adding `unibyte_target` changed the wire format, so
corpora saved before it replay as different cases.
`regex_existence_dfa` compares forward and backward searches with the
existence DFA filtering candidates (`NEOVM_REGEX_DFA=on`, the DFA built at
once) against the matcher alone, including the fail-stack overflow flag, and
requires `verify` mode to find no contradicted verdict.

These targets compare independent NeoVM engine paths, not GNU directly.
Confirm candidate findings against the attested GNU oracle before calling them
GNU divergences, with the same unibyte/multibyte, case-fold and syntax settings.

The weekly and manually dispatched `regex-fuzz` CI job first builds all three
targets, then gives each a five-minute budget. An earlier finding does not skip
the other targets. It restores evolving corpora and uploads crash artifacts,
build/run logs and a phase-outcome summary. A compile failure explicitly means
no fuzz coverage ran. The fuzz workspace's `Cargo.lock` pins dependencies
without adding them to the production workspace. Exact replay also requires
the recorded nightly toolchain and input corpus.

The same job also runs an independent, bounded public-Elisp comparison against
the pinned GNU Emacs 31.1 oracle. This phase runs even after an internal fuzz
finding or fuzz-target compile failure. It sets up and attests the oracle using
the repository's normal action, fresh-builds Neomacs with the workspace Rust
toolchain and `cargo xtask fresh-build --profile release-fast`, then invokes
`scripts/ci/regex-fuzz-gnu.py`. Normal editor startup selects the matching
fingerprinted dump beside the binary; the runtime root is the fresh source tree.
The total job limit is 150 minutes to accommodate cold oracle and runtime
builds (bounded at 45 and 60 minutes). The three internal campaigns still each
receive 300 seconds; this does not expand their active fuzzing budgets.

The GNU comparison requests 128 cases: all 48 fixed representative cases,
followed by 80 additions from a fixed seed. Its 120-second total deadline
includes oracle attestation, with a ten-second bound for each process. It uses
representable public strings and compares complete public results, including
match data, captures, point and error data. This is bounded coverage, not an
exhaustive compatibility claim or an automatic replay of arbitrary internal
libFuzzer bytes. Complete semantic differences are **report-only**: they are
retained for triage and do not fail CI. An invalid oracle, failed process,
malformed result protocol or exhausted deadline fails the job; it must not be
reported as completed GNU coverage.

The always-uploaded diagnostics contain `gnu-comparison/result.json`, attestation
commands and profile/features, each case's exact Elisp and inputs, both editors'
commands, exit codes and raw output, plus phase logs and `outcomes.json`. A
successful comparison phase means the requested report completed; inspect its
candidate count and case records for semantic differences. A skipped comparison
has no GNU evidence. `result.json` records `editor_git_commit` from the editor
binary's `--version` line (`Git commit:`), which is the commit that built that
binary. The output directory must not already exist. Required arguments are
`--editor`, `--oracle`, `--manifest`, and `--output-dir`:

```sh
python3 scripts/ci/regex-fuzz-gnu.py \
  --editor target/release-fast/neomacs \
  --oracle "$ORACLE/bin/emacs" \
  --manifest "$ORACLE/share/gnu-emacs-oracle/build-manifest" \
  --runtime-root . \
  --output-dir "$OUT" \
  --budget-secs 120 --cases 128 --process-timeout-secs 10
```

`$ORACLE` is a prefix `scripts/ci/check-gnu-oracle.sh` has accepted. `$OUT` is
a new directory.

Generated corpora, crash artifacts, coverage output, and fuzz build products are
intentionally ignored. When a target finds a divergence:

1. Minimize the artifact with `cargo +nightly fuzz tmin`.
2. Add the minimized semantic case as a normal `neovm-core` regression test.
3. Fix the implementation and run the normal suite.
4. Re-run the relevant fuzz target against the artifact before deleting it.

This keeps every known bug permanently guarded without making ordinary test
completion depend on an arbitrary fuzzing time budget.
