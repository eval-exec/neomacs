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
anchored matching and forward/backward search. `regex_search_optimizations`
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
no fuzz coverage ran. The fuzz workspace has its own committed `Cargo.lock`, so
those campaigns are reproducible without adding nightly-only dependencies to
the production workspace.

Generated corpora, crash artifacts, coverage output, and fuzz build products are
intentionally ignored. When a target finds a divergence:

1. Minimize the artifact with `cargo +nightly fuzz tmin`.
2. Add the minimized semantic case as a normal `neovm-core` regression test.
3. Fix the implementation and run the normal suite.
4. Re-run the relevant fuzz target against the artifact before deleting it.

This keeps every known bug permanently guarded without making ordinary test
completion depend on an arbitrary fuzzing time budget.
