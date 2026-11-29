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

## Verified suffix-admission fix (2026-11-29)

The fresh buffer path makes the suffix decision in
`buffer_source::text_run::whole_run_clip`: when a whole-run append is clipped
after admitting a prefix, it returns the source position immediately after
that prefix. `BufferSourceTextRunRenderRequest::render_and_apply` reports that
resume point so the producer can append the remaining text as a fresh run.
That decision is an **admission refusal at the row edge**, before the row is
closed. This gives joining scripts a new shaping context for the remaining
text. A zero-prefix refusal follows the fresh path's scalar-element fallback.

The worker previously kept the captured whole-run plan until it closed the
row. At x=772 it therefore used the Alef from shaped `سلام` (glyph 11, 6.064
px, snapped to 6) and rejected it at max x=776. The fresh producer retried
`ام`, whose Alef is glyph 8 (3.808 px, snapped to 4), and admitted it exactly
at x=776. Per-glyph quantization was already correct; the missing behavior was
the producer's immediate retry of the unconsumed tail.

The worker now mirrors that clipped-run branch: after a complex-script run
admits a prefix and clips, it repeatedly forms the remainder with
`clipped_display_item_remainder_after_chars`, reshapes it through the shared
`measure_item_text_run` function, and appends it at the current pen. Resumed
scalar fallback also applies to the freshly measured suffix. Every shaped
glyph still goes through `GlyphAdvanceQuantization::SnapToIntegerPixels`
individually. The existing equality assertion is unchanged. The long Unicode
worker test now runs both `snap` and `preserve`, with wrapping on and off.

The standard pinned layout catalog's monospace fixtures were probed for the
ASCII `A` advance at integer sizes 9–20: Noto Sans Mono, M+ 1 Code, DejaVu Sans
Mono, Ubuntu Mono, JetBrains Mono, JetBrainsMono Nerd Font, Symbols Nerd Font
Mono, and Hack. All measured advances were integral at those sizes, so the
40-character check remains synthetic (7.22 px per character; 40 × round(7.22)
= 280 px).

Verification (all test runs used `--test-threads=1`):

- `cargo test -q -p neomacs-layout-engine --lib -- --exact engine::tests::offscreen_row_test::worker_prepares_long_unicode_source_fragments --test-threads=1`
  — **PASS**, 1 test; test body exercises both `snap` and `preserve`.
- `cargo test -q -p neomacs-layout-engine --lib engine::tests::offscreen_row_test:: -- --test-threads=1`
  — **PASS**, 143 passed, 0 failed.
- `cargo test -q -p neomacs-layout-engine --lib worker_arabic_shaped_wrap_matches_fresh_layout_for_advance_policies -- --test-threads=1`
  — **PASS**, 1 passed; covers both policies.
- `cargo test -q -p neomacs-layout-engine --lib forty_fractional_ascii_glyph_advances_snap_individually -- --test-threads=1`
  — **PASS**, 1 passed; synthetic advance as described above.
- `cargo test -q -p neomacs-layout-engine --lib glyph_quantization_tests -- --test-threads=1`
  — **PASS**, 2 passed.
- `cargo test -q -p neomacs-layout-engine --lib display_row_gui_renderer_snaps_proportional_glyph_advance_to_integer_pixels -- --test-threads=1`
  — **PASS**, 1 passed.
- `cargo test -q -p neomacs-layout-engine --lib test_frame_params_from_neovm -- --test-threads=1`
  — **PASS**, 1 passed.
- `cargo test -q -p neomacs-layout-engine --lib row_layout:: -- --test-threads=1`
  — **PASS**, 35 passed.
- `cargo test -q -p neomacs-layout-engine --lib engine::tests::chrome_memo_engine_test:: -- --test-threads=1`
  — **PASS**, 8 passed.
- `cargo test -q -p neomacs-layout-engine --lib engine::tests::row_route_rewind_engine_test:: -- --test-threads=1`
  — **PASS**, 2 passed.
- `cargo fmt --all` and `git diff --check` — **PASS**.

## Glyph-level diagnosis attempt (2026-11-29)

Temporary tracing was added at shaping and row admission, then removed. It
reproduced the default-`snap` failure and showed the exact boundary behavior:

- A whole `سلام` shape produced glyph IDs 37, 71, 11, 74 with raw advances
  12.544, 3.520, 6.064, 7.744 px. Under `snap`, these are 13, 4, 6, 8 px.
- A suffix shape of `ام` produced IDs 8 and 74 with raw advances 3.808 and
  7.744 px, snapping to 4 and 8 px. Thus the Alef is 6 px in the whole run,
  but 4 px when the fresh path reshapes the suffix.
- At the observed edge the worker checked the whole-run Alef at pen x=772:
  6 px gives x=778, beyond max x=776, so it rejects the glyph. The fresh path
  reshaped the suffix and checked the Alef at 4 px: x=776, so it admits it.
  The fit check uses the snapped width in both paths; cumulative rounding is
  not involved. This is a shaping-context mismatch caused by resuming the
  worker's captured run with the original glyph plan instead of the fresh
  suffix shaping result.

An attempt to defer worker measurement until captured fragments were
reassembled did not change the failing trace and was reverted. The focused
regression remains unresolved. The 40-character arithmetic check added in
this attempt uses a synthetic 7.22 px advance (40 × round(7.22) = 280 px),
not a pinned font. Noto Sans Mono's test catalog returned an integer advance
at the tried sizes, so it did not satisfy the requested fractional-font
fixture requirement. This attempt is incomplete and does not pass the branch
completion bar.

Final checks for this diagnostic-only update:

- `cargo test -p neomacs-layout-engine --lib -- --exact engine::tests::offscreen_row_test::worker_prepares_long_unicode_source_fragments --test-threads=1`
  — **FAIL**, 0 passed, 1 failed; repeated after the failed worker-order
  experiment was reverted.
- `cargo test -p neomacs-layout-engine --lib worker_arabic_shaped_wrap_matches_fresh_layout_for_advance_policies -- --test-threads=1`
  — **PASS**, 1 passed; the test runs the Arabic wrap case under both `snap`
  and `preserve`.
- `cargo test -p neomacs-layout-engine --lib forty_fractional_ascii_glyph_advances_snap_individually -- --test-threads=1`
  — **PASS**, 1 passed; synthetic 7.22 px glyph advance, total 280 px.
- `cargo fmt --all` and `git diff --check` — **PASS**.

## Follow-up implementation attempt (2026-11-29)

The captured measurement adapter did not expose its selected quantization
policy to the shared append admission code. I carried the policy through that
adapter and applied it to positive advances before row fit/wrap admission.
The shaped-run planner also now snaps each native shaped glyph before adding
glyph advances that share a source cluster. These changes enforce the intended
per-glyph rule in both captured and synchronous admission.

This did **not** resolve the reported trace mismatch. With the regression test's
default `snap` policy, the exact test still fails at
`offscreen_row_test.rs:593`; the offscreen suite reports 142 passed and 1
failed. The first observed mismatch remains worker row ends one character
earlier than fresh layout. The worker measures the 450-byte source as several
captured text fragments, while fresh layout measures the full run and
continuations. That is an observed path difference, not a confirmed root cause
for the row break discrepancy. No compatibility fix is verified yet.

Verification for this attempt:

- `cargo fmt --all` and `git diff --check` — passed.
- `cargo test -p neomacs-layout-engine --lib -- --exact engine::tests::offscreen_row_test::worker_prepares_long_unicode_source_fragments --test-threads=1`
  — **FAIL**, 0 passed, 1 failed.
- The same test was run with its Lisp setup temporarily setting
  `neomacs-glyph-advance-quantization` to `preserve` — **PASS**, 1 passed.
- Focused `worker_arabic_shaped_wrap_matches_fresh_layout_for_advance_policies`
  test — **PASS**, 1 passed for both policies with `word-wrap` enabled.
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
  — **FAIL**, 142 passed and the reported regression failed.
- `cargo test -p neomacs-layout-engine --lib engine::tests::row_route_rewind_engine_test -- --test-threads=1`
  — **PASS**, 2 passed.
