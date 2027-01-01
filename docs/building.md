# Building NEO Emacs from Source

Prebuilt binaries for Linux, macOS, and Windows are available on the
[releases page](https://github.com/eval-exec/neomacs/releases) — building from source
is only needed for development or unsupported platforms.

## Prerequisites

- **Rust** (stable, pinned via `rust-toolchain.toml` — rustup installs it automatically)
- **Texinfo** (`makeinfo` and `install-info`, needed to build the shipped manuals)
- **GStreamer** (optional, for video playback)
- **WPE WebKit** (optional, for the inline browser on Linux)
- **WebKit.framework** (macOS: the inline browser uses the system
  `WKWebView`; nothing to install)
- **VA-API** (optional, for hardware video decode on Linux)
- **GNU Emacs** (optional, for pre-compiling .el files — speeds up bootstrap ~17x)
- **SQLite** is built into Neomacs from the version bundled by `rusqlite`; no
  system SQLite package or runtime library is required

Build commands in this document are run from the repository root.

## Quick Start

```bash
# Optional (recommended): use the repo dev shell (handles all dependencies)
nix develop --accept-flake-config

# Build NEO Emacs (compiles Rust, bootstraps Elisp, generates pdump)
cargo xtask fresh-build --profile release-fast

# On memory-constrained machines (including 8 GiB WSL guests), serialize the
# Cargo compilation stages. This trades build time for a lower peak RSS.
cargo xtask fresh-build --profile release-fast --low-memory

# Run
./target/release-fast/neomacs
```

`release-fast` is the everyday optimized development profile. Shipping and
performance comparisons use `cargo xtask fresh-build --release` and
`./target/release/neomacs`. Do not mix executables and portable dumps across
profiles. The `--version` Build line includes `(profile-epoch 2)` to identify
these profile meanings. Native-video shipping captures require epoch 2 or later.

For development backtraces, enable line tables explicitly:

```sh
CARGO_PROFILE_RELEASE_FAST_DEBUG=line-tables-only \
  cargo xtask fresh-build --profile release-fast
```

This diagnostic option changes code generation; keep it out of performance comparisons.

The fresh build also generates all 66 Info manuals and their directory index
under `info/`, using the built Neomacs to export the Org manuals.

The manuals are incremental like the rest of the default build, as GNU's
`make` builds them from file targets: a manual is compiled again when it was
not built from what is in the tree now. `info/.neomacs-info-inputs` records,
for each manual, its prerequisites and the digests of the files published for
it. The prerequisites are its Texinfo sources with every file they `@include`,
the Org source, its setup files and the exporter of an exported manual, and
`emacs-version` for a manual that includes `emacsver.texi`. They are compared
by content digest, so a checkout that only touches a file recompiles nothing.
A manual whose published file was removed or altered is published again, and
so is the directory index. For an exported manual, what its generated Texinfo
reads is recorded from that file, because the Org source alone does not show
every `@include` the exporter copies into it.

`--bootstrap-clean` compiles every manual again, as GNU's `make bootstrap`
does after `bootstrap-clean` removes them. Combined with `--no-byte-compile` it
keeps the Lisp bytecode and still compiles every manual. A default build that
escalates to a bootstrap-clean build because its bootstrap inputs changed
compiles every manual as well.

To regenerate every manual with an existing binary, run:

```bash
cargo xtask build-info --binary target/release-fast/neomacs
```

Release packaging requires the complete generated manual set, including when
using `--skip-build`. `MAKEINFO` and `INSTALL_INFO` can select alternate host
tool paths.

## Testing

After a fresh build, run the main parity suites with:

```bash
cargo nextest run -p neovm-core --no-fail-fast
cargo nextest run -p neovm-oracle-tests --no-fail-fast
cargo nextest run -p neomacs-tui-tests --no-fail-fast
```

On Linux and macOS, `cargo nextest run` shares preloaded Base and Org-mode
batch zygotes across the oracle tests of one run. The `oracle-zygote-owner`
setup script (`.config/nextest.toml`, `scripts/oracle-zygote-owner.py`) starts
a run owner before the first oracle test and exports its socket to the tests
as `NEOVM_ORACLE_ZYGOTE_OWNER`. No wrapper command is needed.

The owner watches the cargo-nextest process (a pidfd on Linux, a kqueue
`NOTE_EXIT` filter on macOS) and stops when it exits; it has no idle timeout.
It starts zygotes lazily, preserves concurrent test scheduling, and terminates
and waits for its services before it removes its private temporary directory,
which owns the sockets, lockfiles and startup-failure markers. It creates no
`/tmp/nvz-<uid>` cache. Each zygote's stdin is a pipe whose write end only the
owner holds, and a zygote stops at end of file there, so no zygote outlives
its owner, even one killed with SIGKILL.

Set `NEOVM_ORACLE_ZYGOTE=0` to run each oracle form in its own process.
`NEOVM_ORACLE_ZYGOTE_OWNER_LOG=<file>` records the owner's started and
finished events, including its counts and any cleanup errors; the owner
stops after nextest has exited, so they do not affect the run's exit status.
An externally supplied socket is used only within an owned run and is never
reclaimed by the harness.

The TUI harness uses `target/release-fast/neomacs` by default, regardless of the
Cargo test profile. Set `NEOMACS_TUI_NEOMACS_BIN` to use a different binary.

GUI and TUI comparisons resolve GNU only from `NEOVM_FORCE_ORACLE_PATH`.
Build the source pinned in `parity-reference.toml` (GNU Emacs 31.1) with the
repository's recipe, then check its installed source commit, host profile,
features and preloaded Lisp:

```bash
mirror_commit=$(awk -F'"' '/^mirror_commit = / { print $2 }' parity-reference.toml)
emacs_version=$(awk -F'"' '/^emacs_version = / { print $2 }' parity-reference.toml)
prefix="$PWD/tmp/gnu-emacs-oracle"
scripts/ci/build-gnu-oracle.sh "$mirror_commit" "$prefix"
scripts/ci/check-gnu-oracle.sh "$prefix/bin/emacs" "$emacs_version" \
  "$prefix/share/gnu-emacs-oracle/build-manifest" "$mirror_commit"
export NEOVM_FORCE_ORACLE_PATH="$prefix/bin/emacs"
```

Without that explicit checked path, rows that execute GNU fail with
`NEOVM_FORCE_ORACLE_PATH must name a nonempty filesystem path; PATH is not searched`.
The legacy GUI executable variables and `NEOMACS_PARITY_REFERENCE=none` cannot
substitute an unchecked editor. Snapshot-aware rows and pure unit tests need
no GNU binary; a row that always compares two running editors still requires
GNU even when `NEOVM_ORACLE_MODE=snapshot`. Use `NEOVM_ORACLE_MODE=verify` or
`live` when checking observable GNU behavior, as described in `AGENTS.md`.

Set `NEOMACS_TUI_RECORD=on` to write an asciicast v3 recording for every
`TuiSession`. Recording is disabled by default. Core parity tests are grouped
by Rust test name and package parity tests by package scenario:

```text
target/tui-recordings/
├── neomacs-tui-tests/<test-name>/{gnu,neomacs}.cast
└── neomacs-melpa-tests/<scenario>/{gnu,neomacs}.cast
```

Replay a recording with `asciinema play <path>`. Set
`NEOMACS_TUI_RECORD_DIR=<path>` to select another artifact root. A relative
artifact root is resolved from the Cargo workspace. CI explicitly enables
recording for TUI jobs and uploads the resulting casts.

### Integration test target layout

Each crate's integration tests live in ONE test binary. Every file under
`crates/<name>/tests/` is a module of that binary, declared with
`#[path = "..."] mod ...;` from a single root file (for example
`crates/neomacs-tui-tests/tests/tui.rs`), and the crate sets
`autotests = false` plus one `[[test]]` entry in `Cargo.toml`.

Why: every integration target is a separate executable, and each executable
statically links the crate's dependency closure (neovm-core and Cranelift for
most suites). Nextest runs every test in its own process regardless of how
many binaries contain them, so extra binaries only add link work. The TUI
consolidation (commit 03d24940e5, 37 binaries to 1) and the `compat_all`
binary in `neovm-core` are the reference examples.

Exceptions must stay separate and are listed in
`scripts/ci/check-test-targets.py`: custom harnesses (`harness = false`),
targets CI selects with `--test`, and tests with a process-wide global
allocator. CI runs that script in the lint workflow, so a new top-level
`tests/foo.rs` cannot silently become another linked binary.

## Linux (Arch Linux)

```bash
# Install dependencies
sudo pacman -S --needed \
  base-devel autoconf automake texinfo clang git pkg-config \
  gtk4 glib2 cairo \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  wpewebkit wpebackend-fdo \
  wayland wayland-protocols \
  mesa libva \
  libjpeg-turbo libtiff giflib libpng librsvg libwebp \
  ncurses gnutls libxml2 jansson tree-sitter \
  gmp acl libxpm \
  libgccjit

# Install Rust (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Build NEO Emacs (compiles Rust, bootstraps Elisp, generates pdump)
cargo xtask fresh-build --profile release-fast

# Run
./target/release-fast/neomacs
```

Other distributions should follow similar dependency installation with their
package manager.

On Linux (including WSLg), NEO Emacs prefers Wayland when `WAYLAND_DISPLAY` is
set and falls back to X11 if Wayland connection startup fails. To force X11
explicitly, pass `neomacs -d "$DISPLAY"` (or `env -u WAYLAND_DISPLAY neomacs`);
see [FAQ: Wayland vs X11](faq.md#linux-wayland-vs-x11-including-wslg).

## Linux (Fedora, RHEL 9+, and their rebuilds)

```bash
# Install dependencies
sudo dnf install -y \
  gcc gcc-c++ make binutils pkgconf-pkg-config gawk texinfo info \
  ncurses-devel fontconfig-devel freetype-devel glib2-devel \
  gstreamer1-devel gstreamer1-plugins-base-devel libdrm-devel \
  zlib-devel lcms2-devel
# On el9 several of these live in CRB:
#   sudo dnf config-manager --set-enabled crb

# Install Rust (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Build NEO Emacs (compiles Rust, bootstraps Elisp, generates pdump)
cargo xtask fresh-build --profile release-fast

# Run
./target/release-fast/neomacs
```

`libdrm-devel` and `gawk` are easy to miss — the first is linked by
`gstreamer-allocators`, the second generates Lisp during the build — and
`gcc-c++` is required because `simdutf` (via `rio-vt`) compiles C++.

The inline browser (`--features webview`) is **not buildable from Fedora or RHEL
repositories**: neither distro ships WPE WebKit — nothing provides
`pkgconfig(wpe-webkit-2.0)` on either — so `crates/neomacs-webview/build.rs`
fails its probe. That capability needs WPE WebKit and libsoup3 built from source
or from a third-party repository, plus `clang-devel` for bindgen.

The distributed `.rpm` is built on the target distro family rather than on the
packaging host; see [releasing-linux.md](releasing-linux.md) for why, and for
the container command.

## macOS (Experimental)

macOS support is experimental — see
[issue #22](https://github.com/eval-exec/neomacs/issues/22) for status.

### The inline browser (xwidgets)

`xwidget-internal` is provided on macOS, through the system `WKWebView` rather
than WPE: `WKWebView` has no offscreen render path, so the view is a native
`NSView` placed over the GPU surface rather than a texture composited into it.
This is what GNU Emacs does on macOS (`src/nsxwidget.m`), and the placement
algorithm is ported from `src/xwidget.c`.  The adapter lives in
`crates/neomacs-webview/src/platform/macos` and is compiled by the `webview`
Cargo feature, which the darwin production capability row in `Cargo.toml`
requests, so `cargo xtask fresh-build --release` and the Nix package ship it.
`xwidget-internal` is advertised only when that backend is compiled in.

What works, as of the follow-ups to
[issue #300](https://github.com/eval-exec/neomacs/issues/300):

- `xwidget-webkit-browse-url` in any top-level frame: creation, navigation,
  placement, clipping, hiding, resize, and a view moving between frames.
- Measured load progress: `xwidget-webkit-estimated-load-progress` follows
  `WKWebView`'s `estimatedProgress` through key-value observing, and the
  `WKNavigationDelegate` reports the GNU load phases, delivered to Lisp as
  `(xwidget-event load-changed XWIDGET "load-started" | "load-redirected" |
  "load-committed" | "load-finished")`, exactly what `xwidget-webkit-callback`
  in `lisp/xwidget.el` keys its progress timer and buffer title on.  One load
  state per view folds the delegate's milestones and the observed readings
  together, so each progress value reaches Lisp once and nothing follows a
  finished load's `1.0` until the next load starts; a title or URL the page
  loses is reported as empty rather than kept.
- Script results: `xwidget-webkit-execute-script` delivers its optional `FUN`
  the JSON-converted result asynchronously, so `xwidget-webkit-get-selection`
  and `xwidget-webkit-insert-string` work.  As in GNU, `FUN` is not called when
  the script throws.
- Keyboard focus, following `src/nsxwidget.m`: a key that reaches the web view
  stays with Emacs unless the page reports an input element (INPUT or
  TEXTAREA) focused, and `C-g` typed into such an element hands focus back to
  Emacs without being relayed.  The page's answers are checked at the native
  boundary (a redefined `xwHasFocus` returning a non-boolean, or a non-string
  message, is treated as "Emacs keeps the key"), and a probe that completes
  after the view moved to another frame, or after that frame closed, is
  dropped rather than delivered to the old one.  While `isearch-mode` is
  non-nil in the selected window's buffer, Emacs takes focus and the key
  without asking the page; the evaluator publishes that with each frame,
  because the AppKit thread cannot read a buffer-local variable.  Mouse input
  goes through the responder chain.
- New windows: a link with `target="_blank"` or a `window.open` call loads in
  the view that asked, as in GNU Emacs.  No new view or frame is made.
- File uploads: an `<input type="file">` opens the system file panel.
- Downloads: a response the browser cannot display reaches Lisp as
  `(xwidget-event download-callback XWIDGET URL MIME-TYPE FILE-NAME)`, and
  `xwidget-webkit-callback` asks where to save it.  As in GNU Emacs, Lisp
  fetches the URL again, without the page's cookies.

Known gaps:

- GNU's script-blocked branch (a response whose `Content-Security-Policy:
  sandbox` lacks `allow-scripts` sends every key to Emacs without asking the
  page) is not ported; in such a document the focus probe fails and the key
  goes to Emacs anyway.
- Persistent browser profiles are isolated by the OS only on macOS 14 and
  later; older systems fall back to WebKit's process-wide store.

Two more limits come from the overlay technique itself, and GNU Emacs has
shipped with all of them for years: Neomacs UI cannot paint over the web view
(mode line, minibuffer, popups, cursor), and scrolling it lags the
GPU-composited content by about a frame. One further limit GNU shares: a single
web view can be shown in only one window at a time.

Maintainers should use the reproducible signing, notarization, and artifact
verification flow in [releasing-macos.md](releasing-macos.md) rather than
uploading a locally assembled app bundle.

```bash
# Install dependencies (Homebrew)
brew install pkgconf texinfo \
  glib cairo \
  gstreamer gst-plugins-base gst-plugins-good \
  jpeg-turbo libtiff giflib libpng librsvg webp \
  gnutls libxml2 jansson tree-sitter gmp

# Texinfo is keg-only; use its makeinfo and install-info.
export PATH="$(brew --prefix texinfo)/bin:$PATH"

# gmp-mpfr-sys is built with system GMP support. Its build script probes
# GMP with the C compiler directly, so Homebrew's keg must be visible to
# both the C compiler and linker.
export CPATH="$(brew --prefix gmp)/include${CPATH:+:$CPATH}"
export LIBRARY_PATH="$(brew --prefix gmp)/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"

# Install Rust (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Build NEO Emacs
cargo xtask fresh-build --profile release-fast

# Run
./target/release-fast/neomacs
```

## Windows (MSVC)

Building natively on Windows (`x86_64-pc-windows-msvc` or
`aarch64-pc-windows-msvc`) requires:

- **Visual Studio 2022 Build Tools** with the **Desktop development with C++**
  workload (MSVC toolset, tested with 14.44, and the Windows 10/11 SDK, tested
  with 10.0.26100).
- **Rust** via `rustup` (the toolchain is pinned in `rust-toolchain.toml`).
- **`awk` on `PATH`**: `crates/neovm-core/build.rs` runs `awk` when generating
  `charscript.el`. Git for Windows provides one under
  `C:\Program Files\Git\usr\bin` (add it to `PATH` if it is not already).
- **Texinfo** (`makeinfo` and `install-info`) for building the 66 shipped Info
  manuals. Install via [MSYS2](https://www.msys2.org/):

  ```powershell
  # Either the MSYS2 package (installs C:\msys64\usr\bin\{makeinfo,perl.exe,install-info.exe})
  C:\msys64\usr\bin\pacman.exe -S --needed texinfo

  # Or the MinGW64 package (installs C:\msys64\mingw64\bin\{makeinfo.bat,install-info.exe},
  # matching GitHub Actions Windows CI)
  C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-texinfo
  ```

  Do **not** add MSYS2's `mingw64\bin` or `usr\bin` globally ahead of MSVC on
  `PATH` (MinGW compilers/linkers conflict with MSVC). `cargo xtask`
  automatically detects MSYS2's `makeinfo` / `install-info` under `C:\msys64`
  (or `%MSYS2_ROOT%`), invokes extensionless MSYS2 `makeinfo` through its
  sibling `perl.exe`, and prepends that directory to `PATH` only for the
  Texinfo subprocesses.

  To select a custom location explicitly, set `MAKEINFO` and `INSTALL_INFO`:

  ```powershell
  # Example using MSYS2's MinGW64 texinfo
  $env:MAKEINFO     = "C:\msys64\mingw64\bin\makeinfo.bat"
  $env:INSTALL_INFO = "C:\msys64\mingw64\bin\install-info.exe"

  # Or point MAKEINFO at C:\msys64\usr\bin\makeinfo (xtask runs it via sibling perl.exe),
  # or at a one-line makeinfo.bat wrapper:
  #   "C:\msys64\usr\bin\perl.exe" "C:\msys64\usr\bin\makeinfo" %*
  ```

```powershell
# Build NEO Emacs (compiles Rust, bootstraps Elisp, generates pdump and Info manuals)
cargo xtask fresh-build --profile release-fast

# Shipping / release build
cargo xtask fresh-build --profile release

# Run
.\target\release-fast\neomacs.exe
```

## NixOS / Nix

The development shell provides WPE WebKit through
[nix-wpe-webkit](https://github.com/eval-exec/nix-wpe-webkit), so opt-in
`webview` builds do not compile WebKit locally. The default production package
currently enables Linux video but not `webview`; this policy lives in
`Cargo.toml` and is consumed by both `xtask` and `flake.nix`.

The `flake.nix` includes `nixConfig` for the Cachix cache. Pass
`--accept-flake-config` to use it automatically, or configure it system-wide:

**NixOS** — add to your configuration (e.g., `/etc/nixos/configuration.nix`):

```nix
{
  nix.settings.substituters = [ "https://nix-wpe-webkit.cachix.org" ];
  nix.settings.trusted-public-keys = [ "nix-wpe-webkit.cachix.org-1:ItCjHkz1Y5QcwqI9cTGNWHzcox4EqcXqKvOygxpwYHE=" ];
}
```

**Non-NixOS** — add to `~/.config/nix/nix.conf`:

```
extra-substituters = https://nix-wpe-webkit.cachix.org
extra-trusted-public-keys = nix-wpe-webkit.cachix.org-1:ItCjHkz1Y5QcwqI9cTGNWHzcox4EqcXqKvOygxpwYHE=
```

### Build with Nix

The [main-cache workflow](../.github/workflows/cachix-main.yml) is scheduled to
start daily at 04:41 UTC and publishes the full `neomacs` runtime package to
`eval-exec.cachix.org` after successful builds. Maintainers can also run it
manually on `main`. It builds one fixed commit on
`x86_64-linux`, `aarch64-linux`, and `aarch64-darwin`. Each successful native
publish job records its commit and store path in the run summary.

For a prebuilt snapshot, use the full commit from a successful publish job for
your platform:

```bash
nix profile install --accept-flake-config \
  'github:eval-exec/neomacs/<published-commit>#neomacs'
```

The latest `main` commit may be newer than the daily build, and unpinned cache
entries can expire. Nix builds from source when a required path is unavailable.
Release-tag publication remains separate. This publisher uploads runtime
closures, not development shells, checks, or every intermediate build path.

**Option 1** — Trust the `nixConfig` in `flake.nix` (simplest):

```bash
nix build --accept-flake-config

# Or enter development shell
nix develop --accept-flake-config
```

Validate all advertised package/app/dev-shell outputs without building the
large package:

```bash
nix flake check --all-systems --no-build --accept-flake-config \
  --option allow-import-from-derivation false
```

Run the installed-package and Home Manager startup contracts on native Linux:

```bash
nix build --accept-flake-config \
  .#checks.x86_64-linux.installed-package-contract \
  .#checks.x86_64-linux.home-manager-contract
```

Both startup checks use a clean temporary home and deliberately do not pass
`--quick`, `-Q`, or `--no-site-file`.

### Home Manager

In a NixOS flake, follow your system's `nixpkgs` so the installed Neomacs
binary uses the same `glibc` as the host's `/run/opengl-driver` GPU drivers
(Vulkan, EGL, and GBM) without rebuilding `nix-wpe-webkit`:

```nix
{
  inputs.neomacs = {
    url = "github:eval-exec/neomacs";
    inputs.nixpkgs.follows = "nixpkgs";
  };
}
```

Select the package from the Neomacs flake explicitly instead of relying on an
unrelated ambient `pkgs.neomacs` attribute:

```nix
{
  programs.emacs = {
    enable = true;
    package = inputs.neomacs.packages.${pkgs.system}.default;
  };
}
```

The package provides `emacs`/`emacsclient` compatibility names alongside
`neomacs`/`neomacsclient`, so Home Manager's Emacs wrapper can use the same
installed runtime and portable dump.

**Option 2** — Pass Cachix flags directly:

```bash
nix build \
  --extra-substituters "https://nix-wpe-webkit.cachix.org" \
  --extra-trusted-public-keys "nix-wpe-webkit.cachix.org-1:ItCjHkz1Y5QcwqI9cTGNWHzcox4EqcXqKvOygxpwYHE="
```

> **Note:** Both options require your user to be in `trusted-users` in
> `/etc/nix/nix.conf` (e.g., `trusted-users = root @wheel your-username`), or
> configure the cache system-wide as shown above.

### Manual build (inside dev shell)

```bash
cargo xtask fresh-build --profile release-fast

# Lower-memory alternative; equivalent to passing --jobs 1 to every Cargo
# compilation owned by the fresh-build pipeline.
cargo xtask fresh-build --profile release-fast --low-memory
```
