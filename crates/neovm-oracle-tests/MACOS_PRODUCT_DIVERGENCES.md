# macOS product divergences (GNU 31.1 NS oracle)

The macOS reference is now the **NS** build: pinned GNU 31.1 `a360712c9d27`
configured with `--with-ns --disable-ns-self-contained --without-x` (plus the
batch profile's lines) by `scripts/ci/build-gnu-oracle.sh`, attested by
`scripts/ci/check-gnu-oracle.sh` (`(featurep 'ns)`, the NS/TREE_SITTER/LCMS2/
RSVG/WEBP/KQUEUE features, the AppKit native image API and image types, and the
recorded configure line).  An NS build answers `--batch` without a display, so
this is a real GUI reference; the previous `macos-batch`
(`--without-x --without-ns`) oracle was window-system-less and compared a GUI
Neomacs against a batch GNU.

Re-baseline (2026-11-01, macmini, CI-recipe fresh-build tree): the 12,225-test
macOS oracle-parity selection passes unchanged against the NS oracle
(12,225/12,225; no stored expectation changes).  The complete combo (6,613),
divergence (6,742) and cus_start/defvar/fontset/image/face module families
(985) run in `NEOVM_ORACLE_MODE=live` against GNU NS leave **115 unique tests**
where Neomacs differs from GNU NS, grouped below by root cause.  No row is in
the STOP-AND-REPORT window-system-identity class: none of the 116 forms probes
`window-system`, `initial-window-system`, `framep` or `(featurep 'ns)`.

Update (2026-12-26): preloading the NS branch of `lisp/loadup.el` (rows A, B, E)
and earlier per-host table fixes (rows C, D, F) leave **4** of those tests, measured
in `NEOVM_ORACLE_MODE=live` against the attested `macos-ns` oracle.

This file is the shrinking work queue: each fix commit deletes its rows.
Every row is a product divergence to fix; no row may be closed by
weakening, skipping or re-scoping a test, and no family is excluded from a
parity selection merely because it fails (user rule, 2026-11-01).  The
pre-NS batch-era rows are superseded (that oracle had no `syms_of_image`/
`syms_of_fontset` at all, so e.g. `image-types`/`x-bitmap-file-path` being void
said nothing about Neomacs's own GUI surface).

Reproduce a row: build the NS oracle with the recipe, then
`NEOVM_ORACLE_MODE=live NEOVM_FORCE_ORACLE_PATH=<ns-prefix>/bin/emacs cargo
nextest run -p neovm-oracle-tests --test oracle --lib -E 'test(=NAME)'`.

## C. Host-keyed variable/function/doc tables (`ns-*` vs X11-only `x-*`) (2 tests)

GNU source: the NS build registers the NS names and omits the X11-only ones.
  - `src/nsterm.m:11568-11720`: `ns-alternate-modifier`, `ns-command-modifier`,
    `ns-control-modifier`, `ns-function-modifier`, `ns-antialias-text`,
    `ns-confirm-quit`, `ns-auto-hide-menu-bar`, `ns-use-native-fullscreen`,
    `ns-use-srgb-colorspace`, `ns-click-through`.
  - `src/nsselect.m:812`: `ns-sent-selection-hooks` (in the NS hook lists).
  - X11-only names Neomacs binds unconditionally: e.g. `x-scroll-event-delta-factor`
    (`src/xterm.c:32821`), `x-auto-preserve-selections` (`src/xterm.c:32964`),
    `x-gtk-use-system-tooltips` (X toolkit builds), `x-bitmap-file-path` is bound
    under NS too but with the recorded bitmapdir (`src/image.c:13268`).
Fix class: per-host platform tables with the GNU file:line for every name.

| # | test | GNU NS | Neomacs |
|---|---|---|---|
| 100 | `oracle_divergence::divergence::advice_hooks_deep::divergence_find_file_hook` | OK (t t (find-file-hook find-file-hooks find-tag-hook first-change-hook focus-in-hook focus-out-hook font-lock-mode-hook font-lock-mode-off-hook font… | OK (t t (find-file-hook find-file-hooks find-tag-hook first-change-hook focus-in-hook focus-out-hook font-lock-mode-hook font-lock-mode-off-hook font… |
| 101 | `snarf_documentation_boundp_clause::oracle_the_c_variables_gnu_declares_here_are_declared_here_too` | OK ((long-line-threshold t "Line length above which to use redisplay shortcuts.") (frame-size-history t "History of frame size adjustments.") (intern… | OK ((long-line-threshold t "Line length above which to use redisplay shortcuts.") (frame-size-history t "History of frame size adjustments.") (intern… |

## D. `x-*`/`ns-*` C function and variable surface (2 tests)

GNU source: under NS, `src/nsfns.m` registers the x-* subset that NS implements
(`x-create-frame:1192`, `x-select-font:1688`, `x-server-vendor:1957`,
`x-display-screens:1985`, `x-open-connection:2111`, ...) with NS error text
("Nextstep windows are not in use or not initialized", `src/nsfns.m:113`), while
`src/xselect.c`/`src/xterm.c` names are absent (`x-get-atom-name`,
`src/xselect.c:3078`; `x-selection-owner-p`, `src/xselect.c:2712`; the
`x-lost-selection-functions`/`x-sent-selection-functions` variables).  NS uses
`src/nsselect.m:397-514` (`ns-own-selection-internal`, ...) instead.
Fix class: per-host function/variable tables.

| # | test | GNU NS | Neomacs |
|---|---|---|---|
| 106 | `oracle_divergence_combo_complex::divergence_combo_complex::case_246::div_cx246_x_select_request_type` | OK (t nil) | OK (t t) |
| 108 | `oracle_divergence_combo_complex::divergence_combo_complex::case_416::div_cx416_x_display_color` | ERR (error "Nextstep windows are not in use or not initialized") | ERR (error "X windows are not in use or not initialized") |

## Deliberate cross-platform policy (outside the fix queue)

### Image cache byte accounting (`image-cache-size`) and `image-mask-p`

**Policy:** Neomacs's `(image-cache-size)` accounting and `(image-mask-p)` follow
the pinned GNU 31.1 `linux-gtk3` (`USE_CAIRO`) contract on every OS (including
macOS), while GPU eviction tracks actual RGBA texture bytes (`width * height * 4`).
Neomacs does **not** emulate `macos-ns`'s AppKit `NSBitmapImageRep` byte counts
or `HAVE_NS`'s `nil`-everywhere `image-mask-p`.

**GNU 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`) source contract:**
- `USE_CAIRO` (`src/image.c:243-246, 2474-2486`): `image_size_in_bytes` adds
  the `CAIRO_FORMAT_RGB24` pixmap (`height * width * 4`) plus, when
  `img->mask != NULL`, a `CAIRO_FORMAT_A8` clipping-mask surface
  (`height * ((width + 3) & ~3)`).
- `HAVE_NS` (`src/image.c:2500-2504`, `src/nsimage.m:260-263, 634-648`):
  `ns_image_size_in_bytes` delegates to `-[EmacsImage sizeInBytes]`
  (`/* Approximate allocated size of image in bytes. */`), summing
  `[bmr bytesPerRow] * [bmr numberOfPlanes] * [bmr pixelsHigh]` across AppKit
  `NSBitmapImageRep` representations.
- `HAVE_NS` never populates `img->mask`: `xpm_load` (`src/image.c:6343-6575`)
  and `image_build_heuristic_mask` (`src/image.c:7368-7452`) guard mask
  allocation with `#ifndef HAVE_NS` and mutate alpha in place via
  `ns_set_alpha` (`initForXPMWithDepth` at `src/nsimage.m:414-434` uses a
  4-plane planar rep, `w * h * 4`); `ns_load_image` (`src/nsimage.m:152-204`,
  under `--with-native-image-api`) sets only `img->pixmap`. As a result,
  `Fimage_mask_p` (`src/image.c:1692-1713`) returns `nil` for every image.
- `src/nsmenu.m:1194-1209`: `update_frame_tool_bar_1` calls `lookup_image` and
  `prepare_image_for_display` for toolbar items on redisplay, re-populating
  `image-cache-size` after `(clear-image-cache t)`.

**Attested `macos-ns` probe (GNU Emacs 31.1 `macos-ns`, `frame-scale-factor = 2.0`):**

Startup toolbar cache on `macos-ns` was `before = 45120`, `r1 = 45120`,
`sit = 45120` (`2 * 22560` across the 10 startup toolbar XPMs), and
`(clear-image-cache t)` followed by `(redisplay t)` re-populated
`(0 22560 22560)` rather than `(0 0 0)`.

| Case | GNU `macos-ns` delta (`add / flush`) | GNU `macos-ns` `image-mask-p` | Neomacs `USE_CAIRO` policy (`add / flush`, `image-mask-p`) |
|---|---|---|---|
| `png-rgb` (5×3 opaque RGB) | `+60 / -60` | `nil` | `+60 / -60`, `nil` |
| `png-rgb` `:mask heuristic` | `+60 / -60` | `nil` | `+84 / -84`, `t` (+24 A8) |
| `png-rgb` `:mask nil` | `+60 / -60` | `nil` | `+60 / -60`, `nil` |
| `png-rgba` (2×1 RGBA) | `+8 / -8` | `nil` | `+8 / -8`, `nil` |
| `png-rgba` `:mask heuristic` | `+8 / -8` | `nil` | `+12 / -12`, `t` (+4 A8) |
| `png-trns-bin` (2×1 binary `tRNS`) | `+8 / -8` | `nil` | `+12 / -12`, `t` (+4 A8) |
| `png-trns-bin` `:mask nil` | `+8 / -8` | `nil` | `+8 / -8`, `nil` |
| `png-trns-semi` (2×1 semi `tRNS`) | `+6 / -6` (AppKit 3bpp rep) | `nil` | `+8 / -8`, `nil` |
| `gif-1x1` | `+4 / -4` | `nil` | `+4 / -4`, `nil` |
| `svg-5x3` (`:scale 1`) | `+240 / -240` (Retina 2× raster) | `nil` | `+60 / -60` at 1×, `nil` |
| `svg-5x3` `:mask heuristic` | `+240 / -240` (Retina 2× raster) | `nil` | `+84 / -84` at 1×, `t` |
| `xpm-5x3` (`None` pixel) | `+60 / -60` | `nil` | `+84 / -84`, `t` (+24 A8) |
| `xpm-5x3` `:mask nil` | `+60 / -60` | `nil` | `+60 / -60`, `nil` |

Neomacs runs a single cross-platform `wgpu` + Rust image decoder (`window-system`
`= neo`) without AppKit `NSBitmapImageRep`s. Emulating `macos-ns` would either
require emulating AppKit representation quirks (3bpp semi-`tRNS`, Retina-scaled
SVG byte counts, toolbar re-population after clear) and returning `nil` from
`image-mask-p` for all images on macOS, or dropping mask bytes alone and making
`image-mask-p` disagree with `image-cache-size` while matching neither oracle.
Keeping one `USE_CAIRO`-pinned contract across all OSes avoids both.
