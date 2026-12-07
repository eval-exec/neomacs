# Neomacs test fonts

This dev-only crate downloads the pinned Spleen 2.2.0 release, a
commit-pinned W3C WOFF2 collection test, Noto Color Emoji 2.051, and the
fonts-ubuntu 0.869+git20240321 / DejaVu 2.37 faces the Linux GUI CI job
installs (`neomacs_test_fonts::desktop_fonts()`) on first use, verifies their
SHA-256 digests (archives and every extracted face), and caches the selected
font files in the shared directory from `font_fixture_cache_root`. A nonempty
`NEOMACS_FONT_FIXTURE_CACHE` wins, then
`$XDG_CACHE_HOME/neomacs/font-fixtures`, then
`$HOME/.cache/neomacs/font-fixtures`. The workspace `tmp/font-fixtures`
directory is only the last resort, when neither home nor XDG is set. No font
binaries are stored in the Git repository. The cache is not per
`CARGO_TARGET_DIR`.

`cargo xtask font-fixtures` (or `python3 scripts/ci/prefetch-font-fixtures.py --workspace .`
without compiling Rust) downloads and sha-verifies every pin once. Tests still
download on a miss unless `NEOMACS_FONT_FIXTURE_OFFLINE` is set to a truthy
value (`1`, `true`, `yes`, `on`). When offline mode is enabled, every accessor
fails closed with `FIXTURE-MISSING:` instead of hitting upstream hosts at test
runtime. A download or pin failure panics with the prefix `FIXTURE-FETCH:`, the
URL, the pinned SHA-256, and the I/O error. Tests do not skip. Delete the cache
directory to force a clean download.

In CI, `.github/actions/setup-font-fixtures` restores the shared
content-addressed cache, runs `scripts/ci/prefetch-font-fixtures.py` to
re-verify every file (or materialize misses before tests start), and exports
both `NEOMACS_FONT_FIXTURE_CACHE` and `NEOMACS_FONT_FIXTURE_OFFLINE=1`.

## Fixture licenses

`LICENSES/` records the redistribution license and upstream pin for the
fixtures used by compatibility tests. Noto Sans Arabic is SIL OFL 1.1
(`LICENSES/OFL-1.1.txt`, `LICENSES/NotoSansArabic-NOTICE.md`); DejaVu faces
ship under the Bitstream Vera license from the pinned DejaVu release.

## Cached-only accessors

Compatibility suites that must not touch the network at test runtime use
`noto_sans_arabic_variable_cached()` / `desktop_fonts_cached()`. They verify
the shared cache produced by `cargo xtask font-fixtures` and panic with a
`FIXTURE-MISSING:` message (a test failure, never a skip and never a
download) when the file is absent or its SHA-256 does not match the pin.
