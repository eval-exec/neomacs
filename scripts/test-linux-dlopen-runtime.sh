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

depends_field="$(linux_dlopen_join_csv "libc6 (>= 2.35)" \
  "${linux_dlopen_deb_depends[@]}" \
  "$linux_dlopen_deb_loader_alternative")"
for pkg in "${linux_dlopen_deb_depends[@]}"; do
  linux_dlopen_field_has_package "$depends_field" "$pkg" || fail "Depends inventory missing $pkg"
done
linux_dlopen_field_has_package "$depends_field" "libc6" || fail "join dropped the existing libc6 token"
linux_dlopen_field_has_package "$depends_field" "$linux_dlopen_deb_loader_alternative" ||
  fail "Depends is missing the loader alternative [$linux_dlopen_deb_loader_alternative]"
if linux_dlopen_field_has_package "$depends_field" libegl1; then
  fail "libegl1 is a separate Depends token; one loader is the alternative"
fi
if linux_dlopen_field_has_package "$depends_field" libvulkan1; then
  fail "libvulkan1 is a separate Depends token; one loader is the alternative"
fi

recommends_field="$(linux_dlopen_join_csv \
  "gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav" \
  "${linux_dlopen_deb_recommends[@]}" \
  "${linux_dlopen_deb_driver_recommends[@]}")"
for pkg in "${linux_dlopen_deb_recommends[@]}" \
  "${linux_dlopen_deb_driver_recommends[@]}" \
  gstreamer1.0-plugins-base gstreamer1.0-libav; do
  linux_dlopen_field_has_package "$recommends_field" "$pkg" || fail "Recommends inventory missing $pkg"
done
for pkg in libegl1 libvulkan1; do
  if linux_dlopen_field_has_package "$recommends_field" "$pkg"; then
    fail "$pkg is still a Recommends token; a missing loader must be Depends"
  fi
done

# A backend that is optional stays out of Depends. A library this tree
# does not open stays out of both fields. libxrender1 is opened by
# display_scale and belongs in Recommends.
linux_dlopen_field_has_package "$recommends_field" libxrender1 ||
  fail "libxrender1 is not a Recommends entry"
for pkg in "${linux_dlopen_deb_recommends[@]}" libxcursor1 libxrandr2 libwayland-cursor0 libwayland-server0; do
  if linux_dlopen_field_has_package "$depends_field" "$pkg"; then
    fail "$pkg is in Depends"
  fi
done
for pkg in libxcursor1 libxrandr2 libwayland-cursor0 libwayland-server0; do
  if linux_dlopen_field_has_package "$recommends_field" "$pkg"; then
    fail "$pkg is in Recommends"
  fi
done

linux_dlopen_assert_appimage_partition || fail "AppImage column is not a partition of the soname lists"
appimage_has() {
  local needle=$1
  shift
  local item
  for item in "$@"; do
    [[ $item == "$needle" ]] && return 0
  done
  return 1
}
for soname in libxkbcommon.so.0 libxkbcommon-x11.so.0 libXi.so.6 libXfixes.so.3 liblcms2.so.2; do
  appimage_has "$soname" "${linux_dlopen_appimage_bundle_sonames[@]}" ||
    fail "AppImage bundle column missing $soname"
  appimage_has "$soname" "${linux_dlopen_appimage_host_sonames[@]}" &&
    fail "AppImage host column also lists bundled $soname"
done
for soname in libX11.so.6 libX11-xcb.so.1 libxcb.so.1 libXrender.so.1 \
  libwayland-client.so.0 libwayland-egl.so.1 libvulkan.so.1 libEGL.so.1 libGLESv2.so.2; do
  appimage_has "$soname" "${linux_dlopen_appimage_host_sonames[@]}" ||
    fail "AppImage host column missing $soname"
  appimage_has "$soname" "${linux_dlopen_appimage_bundle_sonames[@]}" &&
    fail "AppImage would bundle host library $soname"
done

[[ ${#linux_dlopen_deb_depends[@]} -eq ${#linux_dlopen_depends_sonames[@]} ]] ||
  fail "Debian Depends and SONAME lists differ in length"
[[ ${#linux_dlopen_deb_recommends[@]} -eq ${#linux_dlopen_recommends_sonames[@]} ]] ||
  fail "Debian Recommends and SONAME lists differ in length"

[[ $(linux_dlopen_rpm_bits x86_64-unknown-linux-gnu) == '()(64bit)' ]] || fail "x86_64 rpm bits"
[[ $(linux_dlopen_rpm_bits aarch64-unknown-linux-gnu) == '()(64bit)' ]] || fail "aarch64 rpm bits"
[[ $(linux_dlopen_rpm_loader_require '()(64bit)') == '(libEGL.so.1()(64bit) or libvulkan.so.1()(64bit))' ]] ||
  fail "rpm loader alternative: [$(linux_dlopen_rpm_loader_require '()(64bit)')]"
[[ ${#linux_dlopen_rpm_driver_recommends[@]} -ge 2 ]] || fail "rpm driver recommends are missing"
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
