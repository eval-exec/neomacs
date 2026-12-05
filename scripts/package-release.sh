#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/package-release.sh [--target TRIPLE] [--skip-build] [--no-smoke]

Build and package a Neomacs binary release archive.

Options:
  --target TRIPLE Rust target triple, e.g. x86_64-unknown-linux-gnu.
                  Defaults to x86_64-unknown-linux-gnu on Linux,
                  aarch64- or x86_64-apple-darwin on macOS,
                  x86_64-pc-windows-msvc or aarch64-pc-windows-msvc on
                  Windows.
  --skip-build    Package existing artifacts (target/release, or the directory
                  named by NEOMACS_RELEASE_DIR) without running
                  cargo xtask fresh-build --profile release.
  --no-smoke      Do not smoke-test the extracted archive.

Output:
  dist/neomacs-{version}-{target}.tar.gz

Layout (GNU's, with the archive root as the install prefix):
  bin/{neomacs,neomacsclient}
  libexec/neomacs/{version}/{target}/   PATH_EXEC: dump and private helpers
  share/neomacs/{lisp,etc,leim,info}
USAGE
}

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux*)   echo "${arch}-unknown-linux-gnu" ;;
    Darwin*)  echo "${arch}-apple-darwin" ;;
    MINGW*|MSYS*|CYGWIN*) echo "${arch}-pc-windows-msvc" ;;
    *)        echo "${arch}-unknown-$(echo "$os" | tr '[:upper:]' '[:lower:]')" ;;
  esac
}

get_version() {
  local v
  v="$(git describe --tags --abbrev=0 2>/dev/null)" && echo "${v#v}" && return
  v="$(git rev-parse --short=12 HEAD 2>/dev/null)" && echo "$v" && return
  echo "0.0.0-dev"
}

binary_ext_for_target() {
  case "$1" in
    *-windows-*) echo ".exe" ;;
    *) echo "" ;;
  esac
}

install_binary_if_present() {
  local name="$1"
  local ext="$2"
  local dest_dir="$3"
  local source="$release_dir/$name$ext"
  if [[ -f "$source" ]]; then
    install -m 0755 "$source" "$dest_dir/$name$ext"
  fi
}

target_triple="$(detect_target)"
skip_build=0
smoke=1

while (($#)); do
  case "$1" in
    --target)
      target_triple="${2:?--target requires a value}"
      shift 2
      ;;
    --skip-build)
      skip_build=1
      shift
      ;;
    --no-smoke)
      smoke=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# shellcheck source=./scripts/lib/archlib.sh
source "$repo_root/scripts/lib/archlib.sh"
# shellcheck source=./scripts/lib/info-manuals.sh
source "$repo_root/scripts/lib/info-manuals.sh"
# shellcheck source=./scripts/lib/build-identity.sh
source "$repo_root/scripts/lib/build-identity.sh"

if ((skip_build == 0)); then
  cargo xtask fresh-build --profile release --bootstrap-clean
fi

# NEOMACS_RELEASE_DIR selects the cargo profile directory to package; the
# release workflow points it at target/release-pgo (see release.yml).
release_dir="${NEOMACS_RELEASE_DIR:-$repo_root/target/release}"
dist_dir="$repo_root/dist"
version="$(get_version)"
product_name="neomacs"
package_name="${product_name}-${version}-${target_triple}"
package_dir="$dist_dir/$package_name"
archive="$dist_dir/$package_name.tar.gz"
binary_ext="$(binary_ext_for_target "$target_triple")"

required_artifacts=(
  "$release_dir/neomacs$binary_ext"
  "$release_dir/neomacsclient$binary_ext"
  "$release_dir/neomacs.pdump"
)
if [[ "$target_triple" == *-windows-* ]]; then
  required_artifacts+=("$release_dir/cmdproxy$binary_ext" "$release_dir/runneomacs$binary_ext")
fi
for required in "${required_artifacts[@]}"; do
  if [[ ! -f "$required" ]]; then
    echo "missing required release artifact: $required" >&2
    echo "run cargo xtask fresh-build --profile release first, or omit --skip-build" >&2
    exit 1
  fi
done

neomacs_validate_info_manuals "$repo_root/info" "$release_dir/neomacs$binary_ext"
neomacs_require_uninstrumented_binary "$release_dir/neomacs$binary_ext"

# A skipped build is safe only when the artifact itself proves the product
# boundary. Direct linkage makes this an authoritative ELF property: the Linux
# product declares `video`, so its binary must link GStreamer.
if [[ "$target_triple" == *-linux-* ]]; then
  if ! readelf --dynamic "$release_dir/neomacs$binary_ext" 2>/dev/null \
    | grep -Eq 'Shared library: \[libgstreamer-1[.]0[.]so'; then
    echo "full executable does not link GStreamer" >&2
    exit 1
  fi
fi

# GNU's archlibdir, `${libexecdir}/emacs/${version}/${configuration}'
# (configure.ac:290), with the package directory as the prefix.  This is what
# the binary probes for (crates/neovm-core/src/emacs_core/system/path_exec/mod.rs) and what
# `exec-directory' names once the tree is installed.
archlib_rel="$(neomacs_archlib_relpath "$repo_root/Cargo.toml" "$target_triple")"
archlib_dir="$package_dir/$archlib_rel"

rm -rf "$package_dir" "$archive"
mkdir -p "$package_dir/bin" "$package_dir/share/neomacs" "$archlib_dir"

# GNU's lib-src split (lib-src/Makefile.in): user-facing INSTALLABLES to
# bindir, private UTILITIES to archlibdir.  neomacsclient is our emacsclient
# and belongs on $PATH; the dumper and harness builds are ours alone.
for binary in neomacs neomacsclient; do
  install_binary_if_present "$binary" "$binary_ext" "$package_dir/bin"
done
for binary in neomacs-temacs bootstrap-neomacs; do
  install_binary_if_present "$binary" "$binary_ext" "$archlib_dir"
done
if [[ "$target_triple" == *-windows-* ]]; then
  install_binary_if_present "runneomacs" "$binary_ext" "$package_dir/bin"
  install_binary_if_present "cmdproxy" "$binary_ext" "$archlib_dir"
fi

# GNU installs one dump into a self-contained archlib and lets `load_pdump'
# find it on its fourth rung, `PATH_EXEC/basename(argv0).pdmp'
# (src/emacs.c:1096-1120; Makefile.in:639 for the NS case).
install -m 0644 "$release_dir/neomacs.pdump" "$archlib_dir/neomacs.pdump"

cp -a lisp "$package_dir/share/neomacs/"
cp -a etc "$package_dir/share/neomacs/"
cp -a leim "$package_dir/share/neomacs/"
cp -a info "$package_dir/share/neomacs/"

if [[ "$target_triple" == *-linux-* ]]; then
  scripts/install-linux-desktop-assets.sh "$package_dir"
fi

install -m 0644 README.md "$package_dir/README.md"
install -m 0644 COPYING "$package_dir/COPYING"

cat >"$package_dir/VERSION" <<VERSION
name: $product_name
target: $target_triple
git: $(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)
built: $(date -u +%Y-%m-%dT%H:%M:%SZ)
VERSION

# Every member is recorded as owned by root (0/0), not by the account that
# staged it -- on the release runner an unprivileged uid/gid (1001).  Root
# unpacking the tarball (install.sh --prefix, or a manual `tar -x` into
# /usr/local or /opt) restores the recorded owner, which would hand the
# installed binary, dump and Lisp tree to whichever local account holds that
# number.  Numeric, so no name lookup on the unpacking host can remap it.
# Root restores the recorded modes too, so nothing is left writable by group
# or others, as GNU's make-dist does (--mode=go-w; GNU tar only, hence chmod).
chmod -R go-w "$package_dir"
tar --owner=0 --group=0 --numeric-owner -C "$dist_dir" -czf "$archive" "$package_name"

if ((smoke)); then
  smoke_base="${TMPDIR:-$repo_root/tmp}"
  mkdir -p "$smoke_base"
  smoke_dir="$(mktemp -d "$smoke_base/neomacs-release-smoke.XXXXXX")"
  trap 'rm -rf "$smoke_dir"' EXIT
  tar -C "$smoke_dir" -xzf "$archive"
  # Check the EXTRACTED tree, not the staging directory: the archive round
  # trip is where a dropped directory or a lost mode would show up, and the
  # archlib check is the one that proves the extracted binary can find its
  # own dump.
  neomacs_verify_archlib \
    "$smoke_dir/$package_name/bin/neomacs$binary_ext" \
    "$smoke_dir/$package_name/$archlib_rel/neomacs.pdump" \
    "$smoke_dir/$package_name/$archlib_rel" \
    "$smoke_dir/$package_name/share/neomacs"
  NEOMACS_RUNTIME_ROOT="$smoke_dir/$package_name/share/neomacs" \
    timeout 30s "$smoke_dir/$package_name/bin/neomacs$binary_ext" \
      --batch --eval "(kill-emacs 0)"
fi

echo "wrote $archive"
