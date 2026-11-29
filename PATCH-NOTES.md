# Glyph advance quantization

GUI glyphs used to retain fractional font advances while frame geometry used a
whole-pixel character cell. Repeated glyphs could drift across a row and then
jump at face boundaries or alignment points. This change makes integer-pixel
advances the default for GUI frames and keeps fractional advances available.

`neomacs-glyph-advance-quantization` is a Lisp option:

- `snap` (default) rounds each GUI glyph advance to integer pixels.
- `preserve` keeps the measured fractional advance.

Terminal frames always use integer-pixel advances. Changing the Lisp option
requests `force-window-update` so retained body layout is rebuilt. The selected
policy is carried through row measurement, complex text runs, renderer paths,
window chrome, and captured worker row programs.

## Files changed

- `lisp/term/neo-win.el`: defines the option and invalidates displayed layouts
  when it changes.
- `crates/neomacs-layout-engine/src/types.rs` and `neovm_bridge.rs`: carry the
  option into frame/window layout inputs.
- `crates/neomacs-layout-engine/src/display_row/`: select the GUI measurement
  policy consistently for layout, shaped runs, and rendering.
- `crates/neomacs-layout-engine/src/display_status_line.rs`, `engine.rs`,
  `engine/position_chrome.rs`, `engine/scroll_coverage.rs`,
  `buffer_source/`, and `row_layout/`: apply the same policy to chrome and
  retained/captured rows.
- Related layout-engine tests under `display_row/`, `types/`,
  `neovm_bridge/`, `row_layout/`, `buffer_source/`, and `engine/` cover policy
  selection, cumulative positions, renderer snapping, and Lisp assignment.

## Verification

- `cargo fmt --all` — passed.
- `cargo test -p neomacs-layout-engine --no-run` — passed; test binaries built.
- `cargo test -p neomacs-layout-engine glyph_quantization_tests` — passed: 2
  passed, 0 failed.
- `cargo test -p neomacs-layout-engine display_row_gui_renderer_snaps_proportional_glyph_advance_to_integer_pixels`
  — passed: 1 passed, 0 failed.
- `cargo test -p neomacs-layout-engine test_frame_params_from_neovm` — passed:
  1 passed, 0 failed; Lisp assignment reached the layout-engine frame input.
- `cargo test -p neomacs-layout-engine row_layout:: -- --test-threads=1` —
  passed: 35 passed, 0 failed; captured and deferred worker rows retain the
  selected quantization policy.
- `cargo test -p neomacs-layout-engine` — incomplete: 2,752 passed and 73
  failed were reported before the test process terminated with SIGSEGV (signal
  11) in the font-metrics test run. No aggregate test result was produced.
- `cargo build -p neomacs --bin neomacs` — passed.
- `cargo nextest run -p neovm-eval` was unavailable because the `nextest`
  cargo subcommand is not installed. `neovm-eval` is not modified by this
  patch.

## Follow-up regression check (2026-11-29)

The reported long Unicode worker/synchronous trace mismatch still reproduces
under the default `snap` policy. No implementation fix is included in this
follow-up; the comparison shows the first divergence in Arabic text row
consumption, but the worker/synchronous difference has not been isolated to a
verified root cause. The regression test was left unchanged. An exploratory
run with `neomacs-glyph-advance-quantization` set to `preserve` passed, which
does not establish compatibility under the default `snap` policy.

Requested runs, each executed alone with `--test-threads=1`:

- `cargo test -p neomacs-layout-engine --lib -- --exact engine::tests::offscreen_row_test::worker_prepares_long_unicode_source_fragments --test-threads=1`
  — **FAIL**; trace mismatch at `offscreen_row_test.rs:593`.
- `cargo test -p neomacs-layout-engine --lib glyph_quantization_tests -- --test-threads=1`
  — **PASS**, 2 passed.
- `cargo test -p neomacs-layout-engine --lib display_row_gui_renderer_snaps_proportional_glyph_advance_to_integer_pixels -- --test-threads=1`
  — **PASS**, 1 passed.
- `cargo test -p neomacs-layout-engine --lib test_frame_params_from_neovm -- --test-threads=1`
  — **PASS**, 1 passed.
- `cargo test -p neomacs-layout-engine --lib row_layout:: -- --test-threads=1`
  — **PASS**, 35 passed.
- `cargo test -p neomacs-layout-engine --lib engine::tests::chrome_memo_engine_test -- --test-threads=1`
  — **PASS**, 8 passed.
- `cargo test -p neomacs-layout-engine --lib engine::tests::offscreen_row_test -- --test-threads=1`
  — **FAIL**, 141 passed and the reported regression failed.
- `cargo test -p neomacs-layout-engine --lib engine::tests::row_route_rewind_engine_test -- --test-threads=1`
  — **PASS**, 2 passed.
