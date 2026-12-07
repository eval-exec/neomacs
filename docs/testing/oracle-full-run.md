# Whole-host oracle run

`scripts/oracle-full-run.sh` runs the complete `neovm-oracle-tests` package
once, on one host, against that host's own pinned GNU Emacs. It is the
reproducible form of the ad-hoc oracle batches: same binary class, same oracle
mode, ordinary parallel package scheduling, and independently scheduled
engine-matrix arms.

```sh
# inside nix develop (provides NEOVM_LIBFAKETIME_SO), at a batch tip that has
# already run: cargo xtask fresh-build --profile release-fast
scripts/oracle-full-run.sh [LOGDIR]
```

`LOGDIR` defaults to `target/oracle-full-run/<UTC timestamp>` and receives
`header.txt`, the selected phase log(s), and `summary.txt`. The default
whole-package run writes `phase1.log`; the legacy phase-2 selector writes
`phase2.log`.

## Required configuration

| Input | Value | Why |
|---|---|---|
| `NEOVM_BINARY_PATH` | `target/release-fast/neomacs` with `neomacs.pdump` beside it | The optimized **pdump** runtime. Debug binaries have no pdump and boot through loadup: 10-30x slower per oracle child (measured in batch 2f: trivial oracle passes 7-20 s under the debug binary vs 0.8-2.2 s with release) and they SIGABRT on arm64 deep recursion before the JIT stack guard can fire. The script rejects `/debug/` paths and a missing `.pdump`. |
| `NEOVM_FORCE_ORACLE_PATH` | the pinned GNU Emacs **31.1** binary | must be `emacs-31.1` = `a360712c9d272d950d8d8255ef74570f7e90b7d9`. The script refuses any other version rather than silently re-baselining against the wrong oracle. |
| `NEOVM_ORACLE_MODE` | `verify` (default) | `verify` runs GNU **on this host**, asserts the checked-in expectation still matches it, and compares every Neomacs row against that live GNU result. `snapshot` is the fast CI default and never spawns GNU; using it for a whole-host run compares a macOS/arm64 host against a Linux-recorded expectation. The script refuses `snapshot`. |
| `NEOMACS_BIN` | the same optimized runtime | the oracle package also contains MELPA-support probes: the treesit grammar family resolves its runtime through `neomacs_binary()` = `NEOMACS_BIN`, then `NEOVM_BINARY_PATH`, else `<workspace>/target/release-fast/neomacs`. With the binary in an external `CARGO_TARGET_DIR`, the fallback does not exist and all 32 treesit tests fail to spawn (`Launch NotFound`) before any comparison. The script exports the artifact under both names (and `NEOMACS_RUNTIME_ROOT` for consistency with CI). |
| `NEOVM_LIBFAKETIME_SO` | libfaketime shared object | the frozen-clock oracle tests (org-agenda today lines, capture timestamps) preload it in both engines. The nix devShell exports it. |
| `TMPDIR` | `/tmp` when unset | bounded per-case temp roots; long workspace paths are what the oracle sandbox avoids for unix sockets. |

The script records the host, tree HEAD (or "unknown" for a remote copy
without `.git`), oracle version, and the sha256 of both the binary and its
pdump in `header.txt`, so a result is attributable to an exact artifact pair.

## Fresh-build attestation (the stamp)

A binary and the Lisp tree it loads must come from the same
`cargo xtask fresh-build` run. A sync can silently strip the built `.elc`
files (an rsync `--delete` removes build outputs that are not in the source
worktree), and the editor then loads Lisp **sources** instead of the compiled
product. Every observable that depends on load-time macroexpansion changes:
gensym counters (`cps-current-state-279` vs `-5`, from the two engines
macroexpanding different numbers of forms), `gv`/`cl-evenp` definitions, and
`documentation-property` results (a compiled file carries a lazy
`("file.elc" . POS)` doc reference; a source load does not). A whole-host run
against such a tree reports "divergences" that are artifacts of the sync.

`cargo xtask fresh-build` now writes a stamp beside the binary
(`<binary>.fresh-build-stamp`) recording:

- `binary_sha256` — the SHA-256 of the binary the recipe points
  `NEOVM_BINARY_PATH` at;
- `lisp_manifest_sha256` — the **generated-Lisp manifest**: every non-dotfile
  regular file under `<runtime-root>/lisp`, sorted by relative path, hashed as
  `path\0<file-sha256>\n`. It covers sources and `.elc` alike and is
  content-based on purpose: `rsync -a` preserves timestamps, so mtimes cannot
  be evidence.

Three consumers enforce it:

1. `scripts/oracle-full-run.sh` runs `cargo xtask oracle-preflight` before
   anything else and refuses to start on a missing/mismatched stamp, a changed
   manifest, or a preloaded `.el` from `loadup.el` with no `.elc` beside it.
2. The `neovm-oracle-tests` harness verifies the same stamp at startup, on the
   path every oracle comparison goes through (`neomacs_binary_path()`), so an
   ad-hoc `cargo nextest run -p neovm-oracle-tests -E ...` is covered too.
3. The TUI oracle harness verifies it in `assert_neomacs_dumped_runtime`,
   next to the existing pdump attestation. The Lisp root there is
   `NEOMACS_RUNTIME_ROOT/lisp` when that variable selects an out-of-tree or
   staged runtime, and the workspace's `lisp/` otherwise.
4. The MELPA support resolver (`neomacs-melpa-test-support::neomacs_binary`,
   the `NEOMACS_BIN` runtime handed to MELPA and treesit probes) verifies the
   same stamp before returning the binary, so an ad-hoc nextest filter over a
   MELPA-backed oracle family cannot spawn an unattested editor either.  The
   runtime root there is `NEOMACS_RUNTIME_ROOT/lisp`, else the workspace's.

The loadup requirement is taken from `lisp/loadup.el` with GNU's own
`src/Makefile.in` rule (the parser is shared with `xtask`), never from a glob,
so the refusal names the file the build should have produced. Checking the
whole tree would cost a full hash of the 140 MiB Lisp tree plus the 80 MiB
binary in *every* test process — thousands of processes per suite — so the
first process of a nextest run performs the full check and the verdict is
cached in `<binary>.fresh-build-stamp.verified`, keyed by the stamp's own
SHA-256 and by `NEXTEST_RUN_ID`. A new run id or a new stamp re-verifies. The
cache is a cost optimization, not the authority: `cargo xtask
oracle-preflight` always verifies fully.

### The tracked `ldefs-boot.el` restore

`lisp/ldefs-boot.el` is the one tracked file the build regenerates. It is the
bootstrap autoload fallback that `loadup.el` uses only while `loaddefs.el`
does not exist yet:

```elisp
(condition-case nil
    (load "loaddefs")
  (file-error
   (load "ldefs-boot.el")))
```

The final dump runs `loadup` after `loaddefs.el` has been generated, so the
dump consumes the generated `loaddefs.el`, never the regenerated
`ldefs-boot.el`; restoring the tracked bytes after the dump cannot change
runtime behaviour. GNU's own comment in `loadup.el` keeps the tracked copy as
the repository's bootstrap snapshot (`admin/update_autogen` refreshes it
periodically, not every build). `cargo xtask fresh-build` therefore restores
the bytes it found before the generators, *after* the final dump and *before*
writing the stamp, so the stamp describes the checkout tree rather than a
generated bootstrap file. The restore needs no `.git` (a remote lane copy may
have none, or one whose HEAD is a different tree): the bytes the build started
from are the tracked bytes in a clean checkout. The local build scripts'
`git checkout -- lisp/ldefs-boot.el` is now a no-op, and `build-wt.sh` warns
if it ever is not. A deliberate post-stamp edit of `ldefs-boot.el` makes the
preflight and the harnesses refuse (pinned by a unit test).

`NEOVM_SKIP_FRESH_BUILD_STAMP=<non-empty>` is the one documented override. It
exists for deliberate experiments with a runtime the build did not produce
(a hand-made dump, a partially built tree). The value is echoed to stderr by
the verifier, and the recipe logs it, so a run log always records that the
runtime was unattested. Nothing in CI or the oracle recipes sets it.

CI note: `linux.yml` and the macOS oracle job run `cargo xtask fresh-build
--release` in the same job that then runs the oracle suite, so the stamp is
present and matches by construction. The sharded suite consumes the
`neomacs-test-runtime` artifact, which is built by a fresh-build job; that tar
now packages `target/release-fast/neomacs.fresh-build-stamp` beside the binary and
its pdump, and every unpack step asserts the stamp is there. The harness check
is a no-op there and refuses only a sync-stripped or hand-assembled tree.

## Historical aggregate-fixture measurements

Before the matrix was split, fifteen oracle tests ran the aggregate
`inlined_call_semantics::check()`, which evaluated a 39-row engine matrix
including six `NEOVM_GC_STRESS=1` rows. The following measurements describe
those historical aggregate fixtures, not current runtime forecasts. Stress mode
collects at **every allocation-bearing safe point**, so those rows cost the
number of Lisp safe points the form executes. That cost is a property of the
**tree**: on a correctly fresh-built tree (byte-compiled Lisp — the
attestation below refuses anything else) all 15 historical tests measured **28.8-48.2 s
each on treeroot** in VERIFY mode, **15/15 in 100.2 s** with six running
concurrently. On a source-only tree (no `.elc`, the state a sync accident
produces) the same tests took **857 s** locally, because loading
`bytecomp.el` as source executes ~279k extra safe points; that is exactly the
tree state the fresh-build attestation now refuses, so it is not the case the
watchdog must cover.

The per-collection cost was measured independently and is linear: 1k/10k/50k
conses under stress took 1.2/7.8/34.8 s, i.e. ~0.70/0.73/0.69 ms per
allocation-bearing safe point, independent of JIT on/off, JIT threshold,
compile size and compile count; a perf profile attributes >95% of it to GC
root seeding and marking, not the Lisp workload. (`NEOVM_JIT=0` runs the same
rows identically; `NEOVM_GC_STRESS_MAJOR_EVERY=1000000` removes ~42% of the
cost by eliminating the every-8th major.)

## Independent matrix arms and package scheduling

The aggregate matrix fixtures described by those historical measurements have
been split. Each of the 18 fixtures now declares 39 independently scheduled
arm tests, preserving its original form, warmups, expectation and environment
vectors. Every arm uses the ordinary **60 s** oracle watchdog. The obsolete
240 s aggregate allowance and `oracle-slow` profile have been removed.

The recipe's default (`ORACLE_FULL_PHASE=both`) runs the entire oracle package
once with the default nextest profile. The legacy selectors remain available:
`ORACLE_FULL_PHASE=1` selects the non-matrix complement, and `=2` selects the
702 matrix arms. Both subsets use the same default profile; their filters are
disjoint and together cover the package. They do not reserve pool slots or
serialize tests. The matrix selector covers `inlined_call_semantics`, the
inlined backtrace/debugger fixtures, and `fixed_slot_speculation_public`.

## Per-family watchdogs

`.config/nextest.toml` carries the per-family overrides, with the measurement
that sized each one in its comment. The rule that matters when editing them:
**nextest applies only the FIRST matching override**, so a narrow family rule
must sit above the package-wide `package(neovm-oracle-tests)` rule (60 s
single-form hang watchdog). The heavy oracle families currently overridden
are minimax, ucs-normalize / mixed-int-float / consp-atom-listp, the full
regex sweep, the window-tree generative test, and treesit grammar loading.

Watchdog sizing is evidence-based: derive it from the measured release time
and leave a bounded margin large enough for contention, not an open-ended
value. `--final-status-level slow` in the full-package run lists every test that crossed
the 60 s slow threshold with its duration, which is the measurement to use
when a new family needs an override.

## Knob audit: no vacuous engine rows

Every engine knob the oracle matrices set has a production reader. In
particular `NEOVM_JIT` is live: `jit_runtime_enabled()` (`jit/mod.rs`) gates
tier-up at `bytecode/vm.rs` (`BytecodeTierPolicy::for_process` and the OSR
gate), and on the release pdump binary `NEOVM_JIT_STATS_FILE` shows
`compiles=839 native_entries=84276 dispatch=84698/85718` with `NEOVM_JIT=1`
versus `compiles=0 native_entries=0 dispatch=0/0` with `NEOVM_JIT=0`. A
kill-switch cannot change Lisp *values*, so "same result" is not evidence of a
no-op. The only names the oracle crate references without a runtime reader are
harness/fixture knobs with their own consumers (`NEOVM_ORACLE_*`,
`NEOVM_BINARY_PATH`, `NEOVM_LIBFAKETIME_SO`, `NEOVM_WINDOW_PROP_CASES`,
`NEOVM_ACTIVE_MODE_LINE_RESULT`, the `NEOVM_TEST_*` strings inside test data).
Watchdog sizing must not treat any of the engine rows as vacuous.

## Limitations

- Independent arms preserve all stress work. Current run durations must come
  from measurements of this scheduling; the historical aggregate timings
  above do not predict current package or per-arm durations.
- A run with a non-31.1 `emacs` is refused; use the pinned build.
- The script compiles test binaries through nextest, but does not fresh-build
  the runtime. Run `cargo xtask fresh-build --profile release-fast`
  first at the batch tip, and keep the tree and its pdump matched.
