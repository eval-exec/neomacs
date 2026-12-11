#!/usr/bin/env bash
# The dlopen inventory is the source of truth for every Linux package.
# This checks the join, the Depends/Recommends split, and that each
# packager actually reads the inventory. It does not build a package.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=./scripts/lib/linux-dlopen-runtime.sh
source "$repo_root/scripts/lib/linux-dlopen-runtime.sh"

fail() {
  echo "test-linux-dlopen-runtime: $*" >&2
  exit 1
}

got="$(linux_dlopen_join_csv "libc6 (>= 2.35), libx11-6 (>= 2:1.7.2)" libx11-6 libxkbcommon-x11-0)"
want="libc6 (>= 2.35), libx11-6 (>= 2:1.7.2), libxkbcommon-x11-0"
[[ $got == "$want" ]] || fail "join did not keep the versioned libx11-6 and append the new package: [$got]"

got="$(linux_dlopen_join_csv "" libxkbcommon0)"
[[ $got == "libxkbcommon0" ]] || fail "join of an empty field: [$got]"

got="$(linux_dlopen_join_csv "  libc6 (>= 2.35) , libgcc-s1 (>= 4.2) " libxfixes3)"
want="libc6 (>= 2.35), libgcc-s1 (>= 4.2), libxfixes3"
[[ $got == "$want" ]] || fail "join did not trim blanks: [$got]"

depends_field="$(linux_dlopen_join_csv "libc6 (>= 2.35)" "${linux_dlopen_deb_depends[@]}")"
for pkg in "${linux_dlopen_deb_depends[@]}"; do
  linux_dlopen_field_has_package "$depends_field" "$pkg" || fail "Depends inventory missing $pkg"
done
linux_dlopen_field_has_package "$depends_field" "libc6" || fail "join dropped the existing libc6 token"

recommends_field="$(linux_dlopen_join_csv \
  "gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav" \
  "${linux_dlopen_deb_recommends[@]}")"
for pkg in "${linux_dlopen_deb_recommends[@]}" gstreamer1.0-plugins-base gstreamer1.0-libav; do
  linux_dlopen_field_has_package "$recommends_field" "$pkg" || fail "Recommends inventory missing $pkg"
done

# A backend that is optional stays out of Depends. A library this tree
# does not open stays out of both fields.
for pkg in "${linux_dlopen_deb_recommends[@]}" libxcursor1 libxrandr2 libxrender1 libwayland-cursor0 libwayland-server0; do
  if linux_dlopen_field_has_package "$depends_field" "$pkg"; then
    fail "$pkg is in Depends"
  fi
done
for pkg in libxcursor1 libxrandr2 libxrender1 libwayland-cursor0 libwayland-server0; do
  if linux_dlopen_field_has_package "$recommends_field" "$pkg"; then
    fail "$pkg is in Recommends"
  fi
done

[[ ${#linux_dlopen_deb_depends[@]} -eq ${#linux_dlopen_depends_sonames[@]} ]] ||
  fail "Debian Depends and SONAME lists differ in length"
[[ ${#linux_dlopen_deb_recommends[@]} -eq ${#linux_dlopen_recommends_sonames[@]} ]] ||
  fail "Debian Recommends and SONAME lists differ in length"

[[ $(linux_dlopen_rpm_bits x86_64-unknown-linux-gnu) == '()(64bit)' ]] || fail "x86_64 rpm bits"
[[ $(linux_dlopen_rpm_bits aarch64-unknown-linux-gnu) == '()(64bit)' ]] || fail "aarch64 rpm bits"
if linux_dlopen_rpm_bits armv7-unknown-linux-gnueabihf >/dev/null 2>&1; then
  fail "armv7 was accepted as a 64-bit rpm arch"
fi

# The reported library is a hard dependency, under the package name apt
# installs, and the packagers consume the inventory rather than a private list.
linux_dlopen_field_has_package "$depends_field" libxkbcommon-x11-0 ||
  fail "libxkbcommon-x11-0 is not a Depends entry"

for script in package-deb.sh package-rpm.sh package-appimage.sh; do
  grep -q 'scripts/lib/linux-dlopen-runtime.sh' "$repo_root/scripts/$script" ||
    fail "$script does not source the dlopen inventory"
done
grep -q 'linux_dlopen_join_csv' "$repo_root/scripts/package-deb.sh" ||
  fail "package-deb.sh does not merge the inventory into its control fields"
grep -q 'linux_dlopen_depends_sonames' "$repo_root/scripts/package-rpm.sh" ||
  fail "package-rpm.sh does not emit the dlopen sonames"
grep -q 'linux_dlopen_resolve_soname' "$repo_root/scripts/package-appimage.sh" ||
  fail "package-appimage.sh does not bundle the dlopen sonames"
grep -q 'check-deb-trixie.sh' "$repo_root/.github/workflows/release.yml" ||
  fail "the release workflow does not install the .deb in the trixie container"

echo "linux dlopen runtime inventory ok"
