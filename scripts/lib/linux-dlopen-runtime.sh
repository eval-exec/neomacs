#!/usr/bin/env bash
# Libraries the shipped Linux binary opens with dlopen.
#
# dpkg-shlibdeps and rpm's ELF autoreq only see DT_NEEDED. A package built
# from that list installs, then panics on the first display that needs a
# library the binary opens by name (GitHub issue #980: "Library
# libxkbcommon-x11.so could not be loaded"). Every Linux packager in this
# repository reads the inventory from here. Do not add a one-off Depends
# line in a single script.
#
# Two grades:
#
#   Depends / Requires
#     Opened while bringing up the X11 display. Missing one of them panics
#     (libxkbcommon, libxkbcommon-x11) or refuses the connection (the X
#     libraries). A minimal machine that only runs `apt -f install` must
#     receive these. `apt` with Install-Recommends=false still installs
#     Depends, which is the configuration that reproduced #980.
#
#   Recommends
#     A backend the process can start without. Wayland is unused on an
#     X11-only machine. Vulkan, EGL and GLES are wgpu's other device
#     backends: the X11 connection still comes up, and a frame falls across
#     whichever of them is present. liblcms2 is the image-color helper; the
#     subrs return None when it is absent. Debian installs Recommends by
#     default, so a normal install still receives them. An X11-only box
#     that disables Recommends still starts.
#
# Not in this inventory, on purpose, for the tree this file is maintained
# with (winit 0.31.0-beta.5, x11-dl 2.21.0, xkbcommon-dl 0.4.2, wayland-sys
# 0.31.11, ash 0.38, wgpu-hal from neomacs-deps/wgpu):
#
#   libXcursor.so.1, libXrandr.so.2
#     x11-dl can open both. This tree's winit-x11 does not. Cursors are
#     parsed by x11rb, and RandR travels as XCB protocol on the connection
#     it already holds. Xfixes is the X11 extension library winit does open.
#   libXrender.so.1
#     winit does not open it. Neomacs does, in display_scale's X11 startup
#     probe (`XRenderQuerySubpixelOrder`). The open is optional: absence
#     leaves the subpixel order UNKNOWN and glyph rasterization changes, so
#     the library is Recommends, not Depends. The published 0.0.22 binary
#     opened it for the same Neomacs call, not because that winit checkout
#     did.
#   libwayland-cursor.so.0
#     wayland-cursor 0.31 reimplements that library in Rust. Nothing in
#     this tree calls wayland_sys's wayland_cursor_handle().
#   libwayland-server.so.0
#     The client does not open the server library.
#   libfontconfig.so.1
#     Linked (DT_NEEDED). yeslogic-fontconfig-sys dlopens it only with its
#     dlopen feature, which this workspace does not enable, so shlibdeps
#     already records libfontconfig1.
#   librenderdoc.so
#     Optional debug capture inside wgpu. Not a release dependency.
#   tree-sitter grammars, libneomacs-preload.so
#     Opened by name from paths the editor itself ships or the user
#     installs. They are not distro library packages.

# shellcheck disable=SC2034
{
  # Debian runtime package names. No versions: shlibdeps supplies versions
  # for the linked closure, and these packages are named for the SONAME.
  linux_dlopen_deb_depends=(
    libxkbcommon0
    libxkbcommon-x11-0
    libx11-6
    libx11-xcb1
    libxcb1
    libxi6
    libxfixes3
  )

  # Optional backends and the color helper. Kept in Recommends so an
  # X11-only install with recommendations disabled still starts.
  linux_dlopen_deb_recommends=(
    libwayland-client0
    libwayland-egl1
    libvulkan1
    libegl1
    libgles2
    liblcms2-2
    libxrender1
  )

  # SONAMEs, parallel to the Debian lists. RPM records these as
  # provides-style dependencies so el9 and Fedora resolve their own
  # package names. The AppImage does not bundle this whole list: see the
  # bundle and host columns below.
  linux_dlopen_depends_sonames=(
    libxkbcommon.so.0
    libxkbcommon-x11.so.0
    libX11.so.6
    libX11-xcb.so.1
    libxcb.so.1
    libXi.so.6
    libXfixes.so.3
  )

  linux_dlopen_recommends_sonames=(
    libwayland-client.so.0
    libwayland-egl.so.1
    libvulkan.so.1
    libEGL.so.1
    libGLESv2.so.2
    liblcms2.so.2
    libXrender.so.1
  )

  # AppImage column. linuxdeploy `--library` force-deploys and skips the
  # excludelist, then rpaths the binary at the bundled copy, so a bundled
  # libxcb or libwayland-client is loaded ahead of the host Mesa stack
  # (the xcb_send_fd failure). Only sonames that are absent from that
  # excludelist and are not GPU or display-server ABI may be copied in.
  # Every depends and recommends soname is in exactly one of these lists.
  linux_dlopen_appimage_bundle_sonames=(
    libxkbcommon.so.0
    libxkbcommon-x11.so.0
    libXi.so.6
    libXfixes.so.3
    liblcms2.so.2
  )

  linux_dlopen_appimage_host_sonames=(
    libX11.so.6
    libX11-xcb.so.1
    libxcb.so.1
    libXrender.so.1
    libwayland-client.so.0
    libwayland-egl.so.1
    libvulkan.so.1
    libEGL.so.1
    libGLESv2.so.2
  )
}

# Fail when the AppImage column is not a partition of the soname lists.
linux_dlopen_assert_appimage_partition() {
  local -A column=()
  local soname where
  for soname in "${linux_dlopen_appimage_bundle_sonames[@]}"; do
    if [[ -n ${column[$soname]+x} ]]; then
      echo "AppImage column lists $soname twice" >&2
      return 1
    fi
    column[$soname]=bundle
  done
  for soname in "${linux_dlopen_appimage_host_sonames[@]}"; do
    if [[ -n ${column[$soname]+x} ]]; then
      echo "AppImage column lists $soname twice" >&2
      return 1
    fi
    column[$soname]=host
  done
  for soname in "${linux_dlopen_depends_sonames[@]}" "${linux_dlopen_recommends_sonames[@]}"; do
    where=${column[$soname]-}
    if [[ -z $where ]]; then
      echo "AppImage column missing $soname" >&2
      return 1
    fi
    unset "column[$soname]"
  done
  for soname in "${!column[@]}"; do
    echo "AppImage column names $soname, which is not a dlopen dependency" >&2
    return 1
  done
}

# Join a comma-separated Debian dependency field with extra package names.
# An existing item is kept, version constraint included. An extra package
# is skipped when an existing item's first token equals the extra package's
# first token, so `libx11-6` does not duplicate `libx11-6 (>= 2:1.7)`.
linux_dlopen_join_csv() {
  local existing=$1
  shift
  local -a items=()
  local -a parts=()
  local part extra first seen item out
  local IFS=','
  if [[ -n $existing ]]; then
    # shellcheck disable=SC2162 # IFS is the comma split; leading blanks are trimmed below.
    read -r -a parts <<<"$existing"
  fi
  for part in "${parts[@]}"; do
    part="${part#"${part%%[![:space:]]*}"}"
    part="${part%"${part##*[![:space:]]}"}"
    [[ -z $part ]] && continue
    items+=("$part")
  done
  for extra in "$@"; do
    first=${extra%%[[:space:]]*}
    seen=0
    for part in "${items[@]}"; do
      if [[ ${part%%[[:space:]]*} == "$first" ]]; then
        seen=1
        break
      fi
    done
    if ((seen == 0)); then
      items+=("$extra")
    fi
  done
  out=""
  for item in "${items[@]}"; do
    if [[ -z $out ]]; then
      out=$item
    else
      out+=", $item"
    fi
  done
  printf '%s' "$out"
}

# True when PKG is a package token in a comma-separated Debian field.
# A version constraint may follow the name. The match is literal, not a
# regex, so `libx11-6` does not accept `libx11-6-dbg`.
linux_dlopen_field_has_package() {
  local field=$1 pkg=$2
  local padded=", $field,"
  [[ $padded == *", $pkg,"* || $padded == *", $pkg ("* ]]
}

# RPM soname dependencies carry an arch qualifier. Both release arches are
# 64-bit. Anything else is refused: a 32-bit qualifier invented here would
# not be a real provides on the distros this RPM claims to install on.
linux_dlopen_rpm_bits() {
  case "$1" in
    x86_64-* | aarch64-*)
      printf '%s' '()(64bit)'
      ;;
    *)
      echo "linux dlopen soname dependencies are only defined for 64-bit release arches (got $1)" >&2
      return 1
      ;;
  esac
}

# Absolute path ldconfig uses for SONAME on this machine. The AppImage
# build fails closed when the release host cannot see a library the image
# must carry; the alternative is an image that panics on a machine which
# does not have that library installed beside it.
linux_dlopen_resolve_soname() {
  local soname=$1 class line path
  case "$(uname -m)" in
    x86_64) class='x86-64' ;;
    aarch64) class='AArch64' ;;
    *)
      echo "linux_dlopen_resolve_soname: unsupported machine $(uname -m)" >&2
      return 1
      ;;
  esac
  line=$(ldconfig -p | awk -v s="$soname" -v c="$class" '$1 == s && index($0, c) { print; exit }')
  if [[ -z $line ]]; then
    echo "ldconfig has no $soname ($class); install its runtime package before packaging the AppImage" >&2
    return 1
  fi
  path=${line##*=> }
  if [[ ! -e $path ]]; then
    echo "ldconfig names $soname at $path, which is missing" >&2
    return 1
  fi
  printf '%s\n' "$path"
}
