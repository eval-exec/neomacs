#!/usr/bin/env bash
# Build the GNU Emacs parity oracle from the pinned mirror commit.
#
#     scripts/ci/build-gnu-oracle.sh <commit> <prefix> [<work-dir>]
#
# This is the ONE recipe, with one configure line per host family.
# .github/actions/setup-gnu-emacs/action.yml calls it on Linux CI,
# .github/actions/setup-gnu-emacs-macos/action.yml on macOS CI, and the NixOS
# shell `nix develop .#gnu-oracle` (nix/gnu-oracle-shell.nix) calls the same
# file locally, so a local oracle is the CI oracle by construction.  Everything
# that identifies the oracle lives here: the source commit (not a tag), the
# configure line, and the build/install commands.  Callers supply only the
# install prefix -- which `system-configuration-options' reports, and which
# scripts/ci/check-gnu-oracle.sh strips before comparing -- and optionally the
# transport repository the commit is fetched from.
#
# The configure line is load-bearing, not a preference.  On Linux a TTY-only
# build (no GTK3/X11) lacks the 107 window-system mouse bindings, and their
# long keys shift every describe-bindings block's alignment.  On macOS the
# reference is an NS build (--with-ns --disable-ns-self-contained --without-x):
# GNU registers syms_of_image (image.c: x-bitmap-file-path at image.c:13268,
# image-types) and syms_of_fontset (set-fontset-font, fontset.c:2250) only
# under HAVE_WINDOW_SYSTEM/HAVE_NS (src/emacs.c), and Neomacs presents its own
# GUI window system (`neo`), so a window-system-less reference compares a GUI
# editor against a batch one.  NS answers --batch without a display, so the
# "no X server in CI" argument never applied to it.  png/jpeg/gif/tiff and
# heic come from AppKit through the native image API
# (HAVE_NATIVE_IMAGE_API, nsimage.m ns_can_use_native_image_api); the four C
# image libraries are disabled explicitly so the oracle does not depend on
# the runner's floating Homebrew copies and the native path is exercised.
# svg and webp are enabled from Homebrew librsvg/libwebp because GNU's NS
# default probes them (`--with-rsvg`, `--with-webp`, both default-on and
# looked up with pkg-config) and the AppKit UTI answer for those two depends
# on the macOS version; ImageMagick stays off: it adds a floating dependency
# and formats the compared surface does not use.  A --without-x --without-ns
# build (macos-batch) remains available as an opt-in profile for reproducing
# the pre-NS baseline; no CI job builds it.
# On both hosts a native-comp build ships inline docstrings where a canonical
# byte-compiled build has lazy (#$ . N) references, so doc-slot-4 oracle
# records differ, and --without-compress-install keeps the installed Lisp tree
# as plain .el: GNU's default `make install' gzips it and jka-compr then prints
# "uncompressing FILE.el.gz...done" into the message stream the MELPA/TUI
# harnesses compare.
#
# Every characterized profile links SQLite.  GNU configures it on by default
# (OPTION_DEFAULT_ON([sqlite3]), configure.ac:551; detection at
# configure.ac:3645-3680), so a stock GNU 31.1 has the sqlite-* primitives,
# and packages built on them (emacsql, org-roam, forge, the ETAF apps) need
# them to be compared at all.  configure does not fail when the library is
# absent (sqlite3 is not in its MISSING list, configure.ac:5505-5557), so the
# guard is check-gnu-oracle.sh, which requires SQLITE3 and a working
# (sqlite-available-p).
#
# On Linux and Windows the oracle also bundles the pinned Tree-sitter runtime.  GNU's
# `treesit' refuses a grammar whose ABI is newer than the runtime it was
# COMPILED against (src/treesit.c:728-755 compares the language's abi_version
# with TREE_SITTER_LANGUAGE_VERSION); Ubuntu 24.04 ships tree-sitter 0.20
# (ABI 13) while the pinned grammar revisions include ABI 15.  The runtime is
# built into $prefix, configure finds it through $prefix/lib/pkgconfig, and
# the installed executables get a RUNPATH that puts $prefix/lib first, so a CI
# cache HIT resolves it without a compiler, LD_LIBRARY_PATH, or the system's
# tree-sitter.  The macOS NS oracle builds none (an NS build does not need
# X11, and the pinned grammars are a Linux-reference input).
#
# A change here -- including the Tree-sitter pin below -- is a recipe change:
# bump `cache-version` in the setup actions so CI rebuilds its cache.
#
# Environment:
#   EMACS_ORACLE_REPO     git repository to fetch <commit> from
#                         (default https://github.com/emacs-mirror/emacs.git;
#                         the local shell points it at the emacs-mirror clone)
#   EMACS_ORACLE_JOBS     make -j (default: nproc)
#   EMACS_ORACLE_WORKDIR  parent directory for the throwaway source tree
#                         (default: ${TMPDIR:-/tmp})
#   EMACS_ORACLE_KEEP_SRC 1 keeps the source tree after install
#   EMACS_ORACLE_RPATH    extra directories appended to the installed
#                         executables' RUNPATH.  On Linux $prefix/lib is
#                         ALWAYS first (the bundled Tree-sitter runtime); this
#                         value adds the rest, which NixOS needs because it
#                         has no system library path and `make install' does
#                         no patchelf pass.  This changes ELF metadata only --
#                         GNU's dump fingerprint is a compiled-in byte array,
#                         not a hash of the executable file
#                         (src/pdumper.c:5694-5701).
#
# The build writes $prefix/share/gnu-emacs-oracle/build-manifest, which
# check-gnu-oracle.sh uses to prove the installed binary was built by exactly
# this recipe.
set -euo pipefail

readonly usage="usage: $0 <commit> <prefix> [<work-dir>]"

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "$usage" >&2
    exit 2
fi

readonly commit=$1
readonly prefix=$2
readonly workdir=${3:-${EMACS_ORACLE_WORKDIR:-${TMPDIR:-/tmp}}}
readonly repo=${EMACS_ORACLE_REPO:-https://github.com/emacs-mirror/emacs.git}
# A host family can offer more than one characterized reference.  The macOS
# CI action builds the default `macos-ns` oracle; `EMACS_ORACLE_PROFILE=
# macos-batch` builds the window-system-less profile that the pre-NS macOS
# numbers were measured against (opt-in reproduction only; no CI job builds
# it), and `EMACS_ORACLE_PROFILE=macos-x11` builds the X11-window-system
# profile used to compare the window-system Lisp surface against the Linux
# reference (decision (a)).
readonly profile_override=${EMACS_ORACLE_PROFILE:-}
# GNU/Linux has nproc; Darwin does not (and its bash 3.2 does not either).
if [[ $(uname -s) == Darwin ]]; then
    readonly jobs=${EMACS_ORACLE_JOBS:-$(sysctl -n hw.ncpu)}
else
    readonly jobs=${EMACS_ORACLE_JOBS:-$(nproc)}
fi
# Linux-profile bundled runtime pin (see the header).  The macOS profile does
# not build it.
readonly tree_sitter_version=0.26.11
readonly tree_sitter_sha256=1bab01ed21464f3272665b9c60e39ee79f68da1333e80b23f2c9356569d06971
readonly tree_sitter_url="https://github.com/tree-sitter/tree-sitter/archive/refs/tags/v$tree_sitter_version.tar.gz"

if [[ ! $commit =~ ^[0-9a-f]{40}$ ]]; then
    echo "build-gnu-oracle: commit must be a full 40-hex mirror commit, got '$commit'" >&2
    exit 2
fi
if [[ $prefix != /* ]]; then
    echo "build-gnu-oracle: prefix must be absolute, got '$prefix'" >&2
    exit 2
fi

log() { printf 'build-gnu-oracle: %s\n' "$*" >&2; }

# The configure line.  parity-reference.toml pins the commit; this array pins
# what that commit is configured with.  There is one recipe per host family,
# because a window system is not portable: the Linux oracle is a GTK3 build
# whose window-system bindings and face realization the TUI/describe-bindings
# parity depends on, and the macOS oracle is an NS build whose window-system
# Lisp surface (image.c, fontset.c, ns-* names) is what Neomacs's own GUI
# window system is compared against.  macOS also offers two opt-in profiles:
# macos-batch (--without-x --without-ns), the reference the pre-NS macOS
# numbers were measured against, and macos-x11 (Homebrew X11 libraries without
# an X toolkit, no XQuartz and no sudo), used to compare the window-system
# Lisp surface against the Linux reference (decision (a)).  The profile is
# recorded in the manifest and asserted by check-gnu-oracle.sh, and the cache
# key in each setup action hashes this file, so changing a line rebuilds the
# oracle.
case $(uname -s) in
    Darwin)
        if [[ $profile_override == macos-x11 ]]; then
            # Decision (a): the Mac oracle with the Linux reference's
            # window-system feature set.  XQuartz is not needed -- configure
            # only needs the X libraries' headers -- and Homebrew's X11
            # formulae are user installs.  GTK3 is not an option: Homebrew's
            # is Quartz-only and GNU's GTK code requires the X11 backend
            # (gdk_x11_* symbols, src/gtkutil.c:207 onward).
            #
            # The build uses no X toolkit.  The Linux GTK3 reference adds no
            # toolkit-specific C declaration -- every x-* variable lives in
            # xterm.c/xfns.c/xselect.c unconditionally -- but Lucid would add
            # `lucid--menu-grab-keyboard' (`USE_LUCID', src/keyboard.c:14082-
            # 14089), a knob for a toolkit Neomacs neither has nor emulates.
            # X11 without a toolkit keeps the whole HAVE_WINDOW_SYSTEM surface
            # (syms_of_image, the x-* functions, faces) and adds no
            # toolkit name the way Lucid (one DEFVAR_BOOL) and Motif
            # (`motif-version-string') would.  `x-toolkit-scroll-bars' is
            # nil without USE_TOOLKIT_SCROLL_BARS (src/xterm.c:32699-32718);
            # no oracle case compares it.
            profile=macos-x11
            brew_prefix=$(brew --prefix)
            # gmp is keg-only in Homebrew, so its headers/libs are not in
            # $brew_prefix/include|lib; AC_PATH_X accepts colon-separated
            # lists and applies them to every later probe
            # (configure.ac:3507-3515), which is also what lets the image
            # header tests find Homebrew's <png.h>, <jpeglib.h>, ... without
            # unrecorded CPPFLAGS/LDFLAGS.
            brew_gmp=$(brew --prefix gmp)
            configure_args=(
                --with-x
                --without-ns
                --with-x-toolkit=no
                --with-native-compilation=no
                --without-compress-install
                --with-file-notification=kqueue
                --with-gnutls=ifavailable
                --with-xml2=ifavailable
                --with-libgmp=ifavailable
                --with-sound=no
                --without-dbus
                --without-gconf
                --without-libsystemd
                --without-selinux
                --without-gpm
                # SQLite is GNU's default (OPTION_DEFAULT_ON, configure.ac:551);
                # see the header.
                --with-sqlite3
                --with-tree-sitter
                --x-includes="$brew_prefix/include:$brew_gmp/include"
                --x-libraries="$brew_prefix/lib:$brew_gmp/lib"
            )
        elif [[ -z $profile_override || $profile_override == macos-ns ]]; then
            profile=macos-ns
            configure_args=(
                # An NS build: GNU registers syms_of_image (image.c; the
                # window-system Lisp surface, x-bitmap-file-path, image-types)
                # and syms_of_fontset (set-fontset-font) only under
                # HAVE_NS/HAVE_WINDOW_SYSTEM (src/emacs.c), and Neomacs
                # presents its own GUI window system.  NS answers --batch
                # without a display, so CI needs no X server.
                --with-ns
                # The standard $prefix layout (bin/emacs + share/emacs/...)
                # instead of an Emacs.app bundle, so the attested resolver and
                # the installed-Lisp checks work as on the other profiles.
                --disable-ns-self-contained
                --without-x
                # AppKit provides png/jpeg/gif/tiff and heic through the native
                # image API (image.c:13147-13186 and 13226-13246; nsimage.m
                # ns_can_use_native_image_api).  The C libraries stay off so
                # the oracle does not depend on the runner's floating copies
                # and the native path is the one exercised.
                --with-native-image-api
                --without-png
                --without-jpeg
                --without-tiff
                --without-gif
                # svg/webp are GNU's default-on probes; enable them explicitly
                # from Homebrew librsvg/libwebp so their availability does not
                # depend on the macOS version's UTI set.  ImageMagick adds a
                # floating dependency and no format the compared surface uses.
                --with-rsvg
                --with-webp
                --without-imagemagick
                # The Linux reference is a tree-sitter + lcms2 + sqlite3
                # build.  Pinning the same surface keeps host-to-host
                # comparisons about the window system rather than about
                # which Homebrew libraries happened to be installed;
                # check-gnu-oracle.sh requires/forbids these.  SQLite is the
                # SDK's libsqlite3 (no Homebrew copy), so it moves with the
                # macOS release, not with the runner's package set.
                --with-tree-sitter
                --with-lcms2
                --with-sqlite3
                # GNU Emacs 31.1 supports xwidgets on macOS Cocoa using the
                # Apple SDK WebKit.framework (configure.ac:4491-4499).
                --with-xwidgets
                --with-native-compilation=no
                --without-compress-install
                # Darwin's file-notify backend (src/kqueue.c); asking for it
                # explicitly keeps configure from silently dropping notification.
                --with-file-notification=kqueue
                --with-gnutls=ifavailable
                --with-xml2=ifavailable
                --with-libgmp=ifavailable
                --with-sound=no
                --without-dbus
            )
        elif [[ $profile_override == macos-batch ]]; then
            profile=macos-batch
            configure_args=(
                # Opt-in only: the pre-NS macOS reference (no window system).
                --without-x
                --without-ns
                --with-native-compilation=no
                --without-compress-install
                --with-file-notification=kqueue
                --with-gnutls=ifavailable
                --with-xml2=ifavailable
                --with-libgmp=ifavailable
                --with-sound=no
                --without-dbus
            )
        else
            echo "build-gnu-oracle: profile '$profile_override' is not available on $(uname -s)" >&2
            exit 2
        fi
        ;;
    MINGW*|UCRT*)
        # The Windows reference: GNU's native w32 window system, built in an
        # MSYS2 UCRT64 shell (nt/INSTALL.W64; MSYS2's default environment,
        # whose repository now carries the libraries the old MINGW64 one did).  Neomacs's Windows
        # backend is compared against w32font/w32uniscribe/harfbuzz and the
        # w32 frame surface, so the window system is the point of this
        # profile, as on macOS.  The packages it needs are listed in
        # .github/actions/setup-gnu-emacs-windows/packages.txt.
        if [[ -n $profile_override && $profile_override != windows-w32 ]]; then
            echo "build-gnu-oracle: profile '$profile_override' is not available on $(uname -s)" >&2
            exit 2
        fi
        if [[ ${MSYSTEM:-} != UCRT64 ]]; then
            echo "build-gnu-oracle: run the Windows oracle build in an MSYS2 UCRT64 shell (MSYSTEM=${MSYSTEM:-unset})" >&2
            exit 2
        fi
        profile=windows-w32
        configure_args=(
            --with-tree-sitter
            --with-native-compilation=no
            --without-compress-install
            --with-gnutls=ifavailable
            --with-xml2=ifavailable
            --with-libgmp=ifavailable
            # The same choices as the Linux reference: SQLite (loaded as
            # libsqlite3-0.dll through dynamic-library-alist,
            # lisp/term/w32-nt.el:96), no sound, and no host-dependent ACL
            # support.  --with-xwidgets is NOT available on w32: GNU Emacs 31.1
            # configure.ac:4500-4502 explicitly rejects it ("xwidgets requested,
            # it requires GTK3 as X window toolkit or macOS Cocoa as window
            # system.").
            --with-sound=no
            --with-sqlite3
            --disable-acl
        )
        ;;
    *)
        if [[ -n $profile_override && $profile_override != linux-gtk3 ]]; then
            echo "build-gnu-oracle: profile '$profile_override' is not available on $(uname -s)" >&2
            exit 2
        fi
        profile=linux-gtk3
        configure_args=(
            # X11 + GTK3, never PGTK: configure would otherwise prefer PGTK
            # when the Wayland headers are present, which is a different
            # window system.
            --with-x-toolkit=gtk3
            --without-pgtk
            # Enable WebKitGTK xwidgets on GTK3 (configure.ac:4453-4508,
            # 7294-7296; requires webkit2gtk-4.1 and libXcomposite).
            --with-xwidgets
            --with-tree-sitter
            # Real package-notification tests use the oracle as a private
            # D-Bus service; require the native primitives rather than letting
            # configure omit them silently.
            --with-dbus
            --with-native-compilation=no
            --without-compress-install
            --with-gnutls=ifavailable
            --with-xml2=ifavailable
            --with-libgmp=ifavailable
            --with-sound=no
            --without-gconf
            # GSettings stays ENABLED (no --without-gsettings).
            # font-get-system-font answers from the GNOME desktop settings
            # only in a GSettings build; with --without-gsettings it returns
            # nil, and the desktop-font scenarios (the GNU half and the
            # Neomacs half that compares against it) fail with "Initial
            # settings are not isolated" / "Startup ignored desktop font".
            # The CI image and the NixOS shell both provide gio >= 2.26.
            # The macOS profiles need no flag: the action installs no glib,
            # so configure omits GSettings there (and their checks forbid it).
            --without-libsystemd
            --without-selinux
            --without-gpm
            # SQLite is GNU's default (see the header); check-gnu-oracle.sh
            # rejects an oracle that silently built without it.
            --with-sqlite3
            # ACL is auto unless disabled (m4/acl.m4). CI and the main box
            # have no libacl, so their feature line omits ACL. A host with
            # libacl would otherwise build a different oracle, and file-acl
            # rows diverge. check-gnu-oracle.sh forbids ACL on linux-gtk3.
            --disable-acl
        )
        ;;
esac

mkdir -p "$workdir" "$prefix"
src=$(mktemp -d "$workdir/gnu-emacs-oracle.XXXXXX")
ts_work=
cleanup() {
    if [[ ${EMACS_ORACLE_KEEP_SRC:-0} == 1 ]]; then
        log "keeping source tree at $src"
    else
        rm -rf "$src"
    fi
    if [[ -n $ts_work ]]; then
        rm -rf "$ts_work"
    fi
}
trap cleanup EXIT

log "fetching $commit from $repo"
git -C "$src" init -q
# The commit itself, not the tag: the tag is documentation, the commit is the
# identity the parity numbers were measured against.
git -C "$src" fetch -q --depth 1 "$repo" "$commit"
git -C "$src" checkout -q FETCH_HEAD
readonly fetched=$(git -C "$src" rev-parse HEAD)
if [[ $fetched != "$commit" ]]; then
    echo "build-gnu-oracle: fetched $fetched, wanted $commit" >&2
    exit 1
fi

cd "$src"
readonly version=$(
    sed -n 's/^AC_INIT(\[GNU Emacs\], \[\([^]]*\)\].*/\1/p' configure.ac
)
if [[ -z $version ]]; then
    echo "build-gnu-oracle: cannot read the Emacs version from configure.ac" >&2
    exit 1
fi

log "autogen.sh"
./autogen.sh

# configure records CFLAGS/CPPFLAGS/LDFLAGS in `system-configuration-options'
# when they are exported (configure.ac:58-93), so an inherited -march=native or
# -flto would become part of the oracle's identity *and* change code
# generation.  CI exports none of them; be explicit rather than trusting the
# caller's environment.
unset CFLAGS CPPFLAGS LDFLAGS

if [[ $profile == macos-ns ]]; then
    # librsvg and libwebp are looked up with pkg-config, and Homebrew's gnutls
    # is keg-only, so its .pc file is not on the default search path.  The
    # path is a build-environment input, not a configure argument, so it does
    # not enter system-configuration-options; the installed oracle links the
    # libraries at run time (the setup action installs them on a cache hit
    # too).
    export PKG_CONFIG_PATH="$(brew --prefix)/lib/pkgconfig:$(brew --prefix gnutls)/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
fi

if [[ $profile == macos-x11 ]]; then
    # PNG, WEBP, librsvg, lcms2, freetype and tree-sitter are found through
    # pkg-config; the path is a build-environment input, not a configure
    # argument, so it does not enter system-configuration-options.
    export PKG_CONFIG_PATH="$brew_prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    # gnulib's GMP probe runs before AC_PATH_X, so --x-includes cannot reach
    # it; Homebrew's gmp is keg-only (no /opt/homebrew/include/gmp.h), and
    # without system GMP GNU falls back to bundled mini-gmp and drops the
    # GMP feature the Linux reference has.  CPPFLAGS/LDFLAGS are configure's
    # documented environment inputs and ARE recorded in
    # system-configuration-options; the manifest records them too and
    # check-gnu-oracle.sh compares the recorded form.
    export CPPFLAGS="-I$brew_gmp/include"
    export LDFLAGS="-L$brew_gmp/lib"
fi

if [[ $profile == linux-gtk3 || $profile == windows-w32 ]]; then
    log "tree-sitter $tree_sitter_version into $prefix"
    ts_work=$(mktemp -d "$workdir/tree-sitter.XXXXXX")
    curl -fsSL -o "$ts_work/tree-sitter.tar.gz" "$tree_sitter_url"
    echo "$tree_sitter_sha256  $ts_work/tree-sitter.tar.gz" | sha256sum -c -
    tar xzf "$ts_work/tree-sitter.tar.gz" -C "$ts_work"
    # PREFIX belongs on the BUILD too: tree-sitter generates its .pc file
    # with the prefix in effect at build time, and a .pc pointing at
    # /usr/local would send configure to headers that are not there.
    make -C "$ts_work/tree-sitter-$tree_sitter_version" -j"$jobs" PREFIX="$prefix"
    make -C "$ts_work/tree-sitter-$tree_sitter_version" install PREFIX="$prefix"
    test "$(PKG_CONFIG_PATH="$prefix/lib/pkgconfig" \
        pkg-config --modversion tree-sitter)" = "$tree_sitter_version"
    rm -rf "$ts_work"
    ts_work=
    export PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
fi

if [[ $profile == windows-w32 ]]; then
    # GNU's w32 build loads the runtime by name through dynamic-library-alist
    # and, for a language ABI above 14, accepts only libtree-sitter-0.26.dll
    # or libtree-sitter-0.25.dll (lisp/term/w32-nt.el:108-122), the versioned
    # names MSYS2 gives the runtime.  The pinned 0.26 release installs an
    # unversioned DLL, so publish it under the name GNU looks up.  The
    # bootstrap emacs byte-compiles the *-ts-mode files during `make' and
    # loads the runtime then, so $prefix/bin must be on PATH (the Windows
    # DLL search path) for the build as well as for the installed oracle,
    # which carries the DLL next to emacs.exe.
    cp -f "$prefix/bin/libtree-sitter.dll" "$prefix/bin/libtree-sitter-0.26.dll"
    export PATH="$prefix/bin:$PATH"
fi

if [[ $profile == linux-gtk3 ]]; then
    # GNU runs the freshly linked temacs to dump bootstrap-emacs.pdmp while
    # `make` is still running, BEFORE `make install` and the RUNPATH patchelf
    # pass below.  temacs links the pinned runtime from $prefix/lib, so the
    # dynamic loader must find it during the build too; without this the
    # bootstrap dump fails with "libtree-sitter.so.0.26: cannot open shared
    # object file".  LD_LIBRARY_PATH is build-environment only: configure
    # does not record it in system-configuration-options, and the installed
    # oracle still resolves the runtime through its baked-in RUNPATH.
    export LD_LIBRARY_PATH="$prefix/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi

log "configure (prefix $prefix)"
./configure --prefix="$prefix" "${configure_args[@]}"

log "make -j$jobs"
make -j"$jobs"

log "make install"
make install

# The installed Linux oracle must find the bundled Tree-sitter runtime by
# itself: CI's cached tree is restored onto a runner that builds nothing, and
# NixOS has no system loader path.  $prefix/lib goes first so the bundled
# runtime wins over any system tree-sitter; a caller-provided
# EMACS_ORACLE_RPATH (the NixOS shell's library set) is appended for the other
# dynamic libraries.  Other host families keep the caller-driven behavior.
if [[ $profile == linux-gtk3 ]]; then
    if ! command -v patchelf >/dev/null; then
        echo "build-gnu-oracle: patchelf is required to set the oracle RUNPATH" >&2
        exit 1
    fi
    readonly rpath="$prefix/lib${EMACS_ORACLE_RPATH:+:$EMACS_ORACLE_RPATH}"
elif [[ -n ${EMACS_ORACLE_RPATH:-} ]]; then
    if ! command -v patchelf >/dev/null; then
        echo "build-gnu-oracle: EMACS_ORACLE_RPATH is set but patchelf is not on PATH" >&2
        exit 1
    fi
    readonly rpath=$EMACS_ORACLE_RPATH
else
    readonly rpath=
fi

if [[ -n $rpath ]]; then
    log "setting RUNPATH on the installed executables"
    # emacs is the only installed program that links the window-system, image
    # and Tree-sitter libraries.  bin/emacs may be a symlink or a hardlink to
    # bin/emacs-VERSION; patch every non-symlink path so both names work.
    shopt -s nullglob
    for exe in "$prefix"/bin/emacs "$prefix"/bin/emacs-[0-9]*; do
        [[ -f $exe && ! -L $exe ]] || continue
        patchelf --set-rpath "$rpath" "$exe"
    done
    shopt -u nullglob
fi

# A Windows oracle must run without the MSYS2 tree on PATH, as the Linux one
# runs from its RUNPATH: copy the UCRT64 DLLs emacs.exe links, plus every
# library GNU loads at run time through `dynamic-library-alist' (gnutls,
# image and XML libraries, src/w32.c and lisp/term/w32-win.el) together with
# their own UCRT64 dependencies, next to the executable.
if [[ $profile == windows-w32 ]]; then
    log "bundling UCRT64 runtime DLLs into $prefix/bin"
    runtime_dlls=$(
        "$prefix/bin/emacs" --batch --quick --eval \
            '(dolist (entry dynamic-library-alist) (dolist (name (cdr entry)) (princ name) (terpri)))'
    )
    bundle=("$prefix/bin/emacs.exe")
    while IFS= read -r dll; do
        # emacs.exe writes its batch stdout in text mode, so each name ends
        # in CR; a name kept with it matches no file and is skipped silently.
        dll=${dll%$'\r'}
        if [[ -n $dll && -f /ucrt64/bin/$dll ]]; then
            bundle+=("/ucrt64/bin/$dll")
        fi
    done <<<"$runtime_dlls"
    for binary in "${bundle[@]}"; do
        if [[ $binary == /ucrt64/* ]]; then
            cp -f "$binary" "$prefix/bin/"
        fi
        ldd "$binary" | awk '$3 ~ /^\/ucrt64\// { print $3 }' | while IFS= read -r dep; do
            cp -f "$dep" "$prefix/bin/"
        done
    done
fi

readonly manifest_dir="$prefix/share/gnu-emacs-oracle"
readonly manifest="$manifest_dir/build-manifest"
mkdir -p "$manifest_dir"
{
    printf '# GNU Emacs parity oracle build manifest.\n'
    printf '# Written by scripts/ci/build-gnu-oracle.sh; read by check-gnu-oracle.sh.\n'
    printf 'commit=%s\n' "$commit"
    printf 'prefix=%s\n' "$prefix"
    printf 'profile=%s\n' "$profile"
    printf 'emacs_version=%s\n' "$version"
    printf 'build_time=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf 'cc=%s\n' "$(cc --version | head -n 1)"
    # The configure-time host triple.  On Darwin config.guess appends the
    # build host's kernel release (build-aux/config.guess:1457-1458), so this
    # string is a host input the oracle tests must pin rather than infer;
    # check-gnu-oracle.sh compares it with the installed binary.
    printf 'system_configuration=%s\n' \
        "$("$prefix/bin/emacs" --batch --quick --eval '(princ system-configuration)')"
    # The configure-time `bitmapdir` substitution that initializes
    # x-bitmap-file-path (configure.ac:2754-2769, src/image.c:13270).  Like
    # system-configuration it is a build-host input; a batch profile has no
    # syms_of_image and records `unbound`.
    printf 'x_bitmap_file_path=%s\n' \
        "$("$prefix/bin/emacs" --batch --quick --eval '(princ (if (boundp (quote x-bitmap-file-path)) (prin1-to-string x-bitmap-file-path) "unbound"))')"
    if [[ $profile == linux-gtk3 || $profile == windows-w32 ]]; then
        printf 'tree_sitter_version=%s\n' "$tree_sitter_version"
        printf 'tree_sitter_sha256=%s\n' "$tree_sitter_sha256"
    fi
    if [[ $profile == windows-w32 ]]; then
        printf 'w32_feature=%s\n' \
            "$("$prefix/bin/emacs" --batch --quick --eval '(princ (if (featurep (quote w32)) "yes" "no"))')"
    fi
    if [[ $profile == macos-ns ]]; then
        # The NS window-system surface the macOS reference is characterized
        # by.  `ns` is provided by src/nsterm.m:11749 in syms_of_nsterm, so it
        # is true in --batch.  native-image is the AppKit image API
        # (nsimage.m ns_can_use_native_image_api); image-types is recorded
        # because the AppKit UTI set is an OS input.
        printf 'ns_feature=%s\n' \
            "$("$prefix/bin/emacs" --batch --quick --eval '(princ (if (featurep (quote ns)) "yes" "no"))')"
        printf 'native_image_api=%s\n' \
            "$("$prefix/bin/emacs" --batch --quick --eval '(princ (if (image-type-available-p (quote native-image)) "yes" "no"))')"
        printf 'image_types=%s\n' \
            "$("$prefix/bin/emacs" --batch --quick --eval '(prin1 image-types)')"
    fi
    # The full configure invocation, prefix first, exactly as it was run.
    printf 'configure_arg=--prefix=%s\n' "$prefix"
    for arg in "${configure_args[@]}"; do
        printf 'configure_arg=%s\n' "$arg"
    done
    # Configure appends exported CFLAGS/CPPFLAGS/LDFLAGS to
    # system-configuration-options (configure.ac:64-93); the macOS X11
    # profile sets CPPFLAGS/LDFLAGS for keg-only gmp, so record them with
    # the configure line they became part of.
    if [[ $profile == macos-x11 ]]; then
        printf 'configure_env=CPPFLAGS=%s\n' "$CPPFLAGS"
        printf 'configure_env=LDFLAGS=%s\n' "$LDFLAGS"
    fi
} >"$manifest.tmp"
mv -f "$manifest.tmp" "$manifest"

log "installed GNU Emacs $version at $prefix"
log "manifest: $manifest"
