#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/package-rpm.sh [--target TRIPLE] [--skip-build] [--no-smoke]

Build and package an .rpm for NEO Emacs.

Run this ON THE TARGET DISTRO FAMILY, on a host whose libraries the binary was
linked against -- not on whichever machine is convenient.  rpmbuild derives the
library Requires from the payload's ELF and from the build host's rpm, so a
package built on Debian/Ubuntu encodes THAT host's ncurses and glibc symbol
versions, and Fedora cannot satisfy them:

    nothing provides libtinfo.so.6(NCURSES6_TINFO_5.0.19991023)(64bit)

That was issue #388.  The release workflow therefore builds and packages this
RPM inside an el9 container (see the `build-linux-rpm` job in
.github/workflows/release.yml): rpmbuild then records el9's dependencies, and
because el9's glibc (2.34) and ncurses carry no version stamps, the one
artifact installs on RHEL 9 / Rocky / Alma AND upward on Fedora 43+.

Requires rpmbuild to be installed.

Options:
  --target TRIPLE Rust target triple. Defaults to host.
  --skip-build    Reuse existing target/release artifacts (or NEOMACS_RELEASE_DIR).
  --no-smoke      Do not smoke-test the binary.

Output:
  dist/neomacs-{version}-1[<dist>].{arch}.rpm   (the dist tag comes from the
                                                build host: .el9, .fc44, ...)
USAGE
}

get_version() {
  local v
  v="$(git describe --tags --abbrev=0 2>/dev/null)" && echo "${v#v}" && return
  v="$(git rev-parse --short=12 HEAD 2>/dev/null)" && echo "$v" && return
  echo "0.0.0-dev"
}

target_triple="x86_64-unknown-linux-gnu"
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

arch_from_triple() {
  case "$1" in
    x86_64-*)  echo "x86_64" ;;
    aarch64-*) echo "aarch64" ;;
    armv7-*)   echo "armv7hl" ;;
    *)         echo "unknown" ;;
  esac
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# shellcheck source=./scripts/lib/archlib.sh
source "$repo_root/scripts/lib/archlib.sh"
# shellcheck source=./scripts/lib/linux-dlopen-runtime.sh
source "$repo_root/scripts/lib/linux-dlopen-runtime.sh"

dist_dir="$repo_root/dist"
version="$(get_version)"
rpm_arch="$(arch_from_triple "$target_triple")"

if ! command -v rpmbuild &>/dev/null; then
  echo "rpmbuild not found; install rpm-build first" >&2
  exit 1
fi

pkg_args=(--target "$target_triple")
if ((skip_build)); then
  pkg_args+=(--skip-build)
fi
pkg_args+=(--no-smoke)

scripts/package-release.sh "${pkg_args[@]}"

release_tree="$dist_dir/neomacs-${version}-${target_triple}"
if [[ ! -d "$release_tree" ]]; then
  echo "release tree not found: $release_tree" >&2
  exit 1
fi

echo "building .rpm package..."

rpm_topdir="$dist_dir/rpm-topdir"
rm -rf "$rpm_topdir"
mkdir -p "$rpm_topdir"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}

payload="$rpm_topdir/SOURCES/neomacs-payload"
install -d "$payload/usr/bin"
install -d "$payload/usr/share/neomacs"
install -d "$payload/usr/share/doc/neomacs"

install -m 0755 "$release_tree/bin/neomacs" "$payload/usr/bin/neomacs"
extra_bin_files=""
if [[ -x "$release_tree/bin/neomacsclient" ]]; then
  install -m 0755 "$release_tree/bin/neomacsclient" "$payload/usr/bin/neomacsclient"
  extra_bin_files="/usr/bin/neomacsclient
"
fi

# GNU's archlibdir under /usr: the dump and the private helpers.  Owned as a
# directory in %files so every file below it is packaged without listing them.
archlib_rel="$(neomacs_archlib_relpath "$repo_root/Cargo.toml" "$target_triple")"
install -d "$payload/usr/$archlib_rel"
cp -a "$release_tree/$archlib_rel/." "$payload/usr/$archlib_rel/"

cp -a "$release_tree/share/neomacs/." "$payload/usr/share/neomacs/"

install -m 0644 README.md "$payload/usr/share/doc/neomacs/README.md"
install -m 0644 COPYING "$payload/usr/share/doc/neomacs/COPYING"

scripts/install-linux-desktop-assets.sh "$payload/usr"

# rpmbuild's ELF autoreq has the same blind spot as dpkg-shlibdeps: a
# library opened with dlopen is not a Requires. Record the SONAME, with
# the 64-bit qualifier, so el9 and Fedora each resolve their own package
# (issue #980). One GPU loader is a rich Requires. Optional backends and
# the Mesa driver packages are Recommends, matching the .deb.
rpm_bits="$(linux_dlopen_rpm_bits "$target_triple")"
dlopen_requires=""
dlopen_recommends=""
for soname in "${linux_dlopen_depends_sonames[@]}"; do
  dlopen_requires+="Requires:       ${soname}${rpm_bits}"$'\n'
done
dlopen_requires+="Requires:       $(linux_dlopen_rpm_loader_require "$rpm_bits")"$'\n'
for soname in "${linux_dlopen_recommends_sonames[@]}"; do
  dlopen_recommends+="Recommends:     ${soname}${rpm_bits}"$'\n'
done
for pkg in "${linux_dlopen_rpm_driver_recommends[@]}"; do
  dlopen_recommends+="Recommends:     ${pkg}"$'\n'
done

neomacs_verify_archlib \
  "$payload/usr/bin/neomacs" \
  "$payload/usr/$archlib_rel/neomacs.pdump" \
  "$payload/usr/$archlib_rel" \
  "$payload/usr/share/neomacs"

cat >"$rpm_topdir/SPECS/neomacs.spec" <<SPEC
# The payload is a prebuilt binary that Cargo already stripped (strip =
# "debuginfo" in Cargo.toml), so a debuginfo subpackage would carry nothing.
# Without this, rpmbuild on el9 and Fedora emits neomacs-debuginfo anyway --
# redhat-rpm-config enables that by default there -- and the release would grow
# a second, useless .rpm beside the real one.
# This comment names no macro on purpose: rpm expands them even inside
# comments, and expanding the debuginfo macro here corrupts the whole header.
%global debug_package %{nil}
Name:           neomacs
Version:        ${version}
Release:        1%{?dist}
Summary:        NEO Emacs - Extensible text editor

License:        LGPL-3.0
URL:            https://github.com/eval-exec/neomacs

Requires:       fontconfig
Requires:       glib2
${dlopen_requires}${dlopen_recommends}Recommends:     gstreamer1-plugins-base
Recommends:     gstreamer1-plugins-good
Recommends:     gstreamer1-plugins-bad-free
Recommends:     gstreamer1-plugins-ugly-free
Recommends:     gstreamer1-libav

%description
NEO Emacs is an extensible, programmable text editor based on
Emacs Lisp and the Neovim virtual machine, built with Rust.

%install
mkdir -p %{buildroot}
cp -a %{_sourcedir}/neomacs-payload/. %{buildroot}/

%files
%doc /usr/share/doc/neomacs/README.md
%license /usr/share/doc/neomacs/COPYING
/usr/bin/neomacs
${extra_bin_files}/usr/libexec/neomacs/
/usr/share/neomacs/
/usr/share/applications/neomacs.desktop
/usr/share/applications/neomacsclient.desktop
/usr/share/icons/hicolor/scalable/apps/neomacs.svg

%post
update-desktop-database /usr/share/applications 2>/dev/null || :
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || :

%postun
update-desktop-database /usr/share/applications 2>/dev/null || :
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || :

%changelog
* $(date '+%a %b %d %Y') eval-exec <noreply@github.com> - ${version}-1
- Release ${version}
SPEC

# The packager identity is passed as a macro, not written into the spec:
# Fedora's packaging guidelines prohibit `Vendor:` and `Packager:` tags there
# (the build system is meant to own them, and Fedora's own tree had to clean up
# packages that set them).  This build has no distro build system to supply
# them, so it is supplied here and rpm records it in the header, where
# `rpm -qi` shows it.
rpmbuild -bb \
  --define "_topdir $rpm_topdir" \
  --define "_dbpath $rpm_topdir/rpmdb" \
  --define "packager NEO Emacs <noreply@github.com>" \
  --target "$rpm_arch" \
  "$rpm_topdir/SPECS/neomacs.spec"

# Select the package by name rather than by "first .rpm found": on a host with
# redhat-rpm-config (any el9/Fedora, where it arrives with rpm-build) rpmbuild
# also emits neomacs-debuginfo-*, and `find | head -1` would happily copy THAT
# -- an artifact with no /usr/bin/neomacs, which installs to a binary-less
# package.  `%global debug_package %{nil}` in the spec above suppresses it; this
# keeps the selection honest even if a future spec change stops doing that.
mapfile -t rpm_files < <(
  find "$rpm_topdir/RPMS" -type f \
    -name "neomacs-${version}-1*.${rpm_arch}.rpm" \
    -not -name '*-debuginfo-*' -not -name '*-debugsource-*' | sort
)
if ((${#rpm_files[@]} != 1)); then
  echo "expected exactly one neomacs-${version}-1*.${rpm_arch}.rpm under $rpm_topdir/RPMS; found ${#rpm_files[@]}" >&2
  find "$rpm_topdir/RPMS" -type f -name '*.rpm' -print >&2
  exit 1
fi
rpm_file="${rpm_files[0]}"

cp "$rpm_file" "$dist_dir/"
rm -rf "$rpm_topdir"

if ((smoke)); then
  echo "smoke-testing binary..."
  NEOMACS_RUNTIME_ROOT="$release_tree/share/neomacs" \
    timeout 30s "$release_tree/bin/neomacs" --batch --eval "(kill-emacs 0)"
fi

echo "wrote $dist_dir/$(basename "$rpm_file")"
