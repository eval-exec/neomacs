#!/usr/bin/env bash
set -euo pipefail

if [[ $(uname -s) != "Linux" ]] || ! command -v apt-get >/dev/null 2>&1; then
    echo "setup-linux-wpe.sh requires an apt-based Linux environment" >&2
    exit 1
fi

declare -a sudo_cmd=()
if ((EUID != 0)); then
    sudo_cmd=(sudo)
fi

export DEBIAN_FRONTEND=noninteractive

readonly -a packages=(
    build-essential
    ca-certificates
    curl
    git
    pkg-config
    cmake
    m4
    texinfo
    install-info
    libssl-dev
    fontconfig
    libfontconfig1-dev
    libfreetype-dev
    libcairo2-dev
    libncurses-dev
    libglib2.0-dev
    libunwind-dev
    libxkbcommon-dev
    libxkbcommon-x11-dev
    libwayland-dev
    wayland-protocols
    libxcb1-dev
    libxfixes3
    libxrandr-dev
    libxinerama-dev
    libxi-dev
    libxcursor-dev
    mesa-vulkan-drivers
    libvulkan-dev
    libdbus-1-dev
    libsystemd-dev
    libsqlite3-dev
    libxml2-dev
    liblcms2-dev
    gnutls-bin
    libgnutls28-dev
    zlib1g-dev
    libgstreamer1.0-dev
    libgstreamer-plugins-base1.0-dev
    # Headless X11 + D-Bus + fonts for GUI xwidget regressions.
    xvfb
    xauth
    x11-utils
    xdotool
    dbus
    fonts-noto-core
    fonts-dejavu-core
    # WPE WebKit 2.0 runtime (loaded via dlopen at runtime; zero DT_NEEDED).
    libwpewebkit-2.0-1
    glib-networking
    libegl1
    libgles2
    libgl1-mesa-dri
)

"${sudo_cmd[@]}" apt-get update
"${sudo_cmd[@]}" apt-get install -y --no-install-recommends "${packages[@]}"

pkg-config --modversion lcms2
pkg-config --modversion gstreamer-1.0
makeinfo --version >/dev/null
install-info --version >/dev/null
ldconfig -p | grep -Fq 'libWPEWebKit-2.0.so.1'

for program in Xvfb xauth xdpyinfo xdotool dbus-run-session fc-match; do
    command -v "$program" >/dev/null
done
