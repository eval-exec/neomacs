#!/usr/bin/env bash
# Install a built .deb in a clean debian:trixie container and require a
# known state (GitHub issue #980).
#
# dpkg-shlibdeps cannot see libraries the binary dlopens. The package's
# Depends list has to name them, and this job is what fails the release
# when a later edit drops one. The transaction sets
# APT::Install-Recommends=false, so only Depends are installed. Xvfb,
# xauth and fonts-dejavu-core are the test harness, not package
# dependencies: a GUI start that needed a Recommends package would pass
# on a default apt and still panic on the minimal machine that reported
# the bug.
#
# Fail closed. docker missing, the image unreachable, a missing marker,
# a non-zero exit, or the xkbcommon-dl panic "could not be loaded" fails
# the run. There is no skip.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/ci/check-deb-trixie.sh DEB

Install DEB in a clean debian:trixie container, fix dependencies with
apt (recommendations off), and require neomacs to reach a known state
in --batch, in -nw --batch, and under Xvfb.
USAGE
}

inside() {
  export DEBIAN_FRONTEND=noninteractive
  export LANG=C.UTF-8
  export LC_ALL=C.UTF-8
  export TERM=xterm
  apt-get update
  dpkg -i /opt/neomacs.deb || true
  apt-get -o APT::Install-Recommends=false install -y -f
  if ! dpkg-query -W -f '${Status}' neomacs 2>/dev/null | grep -q 'install ok installed'; then
    echo "neomacs is not installed after apt -f" >&2
    exit 1
  fi
  dpkg-query -W -f 'Depends: ${Depends}\nRecommends: ${Recommends}\n' neomacs
  # The library from issue #980. Xvfb does not depend on it, so it is
  # present only because the package Depends on it. Checked before the
  # harness is installed.
  if ! dpkg-query -W -f '${Status}' libxkbcommon-x11-0 2>/dev/null | grep -q 'install ok installed'; then
    echo "Depends did not install libxkbcommon-x11-0" >&2
    exit 1
  fi
  apt-get -o APT::Install-Recommends=false install -y xvfb xauth fonts-dejavu-core

  run_one() {
    local name=$1 marker=$2
    shift 2
    local log="/tmp/neomacs-${name}.log"
    local status=0
    timeout 120s "$@" >"$log" 2>&1 || status=$?
    cat "$log"
    if grep -E 'could not be loaded|failed to load libxcb|Failed to load one of xlib' "$log"; then
      echo "FAIL: $name panicked while loading a dlopen library" >&2
      exit 1
    fi
    if ! grep -F "$marker" "$log"; then
      echo "FAIL: $name did not reach $marker (exit $status)" >&2
      exit 1
    fi
    if [[ $status -ne 0 ]]; then
      echo "FAIL: $name exited $status after printing $marker" >&2
      exit 1
    fi
    echo "OK: $name"
  }

  # `princ` to `external-debugging-output` reaches the process stderr in a
  # GUI session as well as in --batch. The echo area would swallow a bare
  # princ, and the marker would never land in this log.
  local eval_prefix='(progn (princ "'
  local eval_suffix='" '"'"'external-debugging-output) (kill-emacs 0))'
  run_one batch neomacs-batch-ok \
    neomacs --batch --eval "${eval_prefix}neomacs-batch-ok\n${eval_suffix}"
  run_one tty neomacs-tty-ok \
    neomacs -nw --batch --eval "${eval_prefix}neomacs-tty-ok\n${eval_suffix}"
  run_one gui neomacs-gui-ok \
    xvfb-run -a neomacs --eval "${eval_prefix}neomacs-gui-ok\n${eval_suffix}"
}

if [[ ${CHECK_DEB_INSIDE:-} == 1 ]]; then
  inside
  exit 0
fi

if [[ $# -eq 1 && ($1 == -h || $1 == --help) ]]; then
  usage
  exit 0
fi
if [[ $# -ne 1 ]]; then
  usage >&2
  exit 2
fi

deb=$1
if [[ ! -f $deb ]]; then
  echo "deb not found: $deb" >&2
  exit 1
fi
if ! command -v docker >/dev/null 2>&1; then
  echo "docker is required to install the .deb in debian:trixie; refusing to skip" >&2
  exit 1
fi
deb="$(readlink -f "$deb")"
script="$(readlink -f "${BASH_SOURCE[0]}")"

docker run --rm \
  -e CHECK_DEB_INSIDE=1 \
  -v "$deb:/opt/neomacs.deb:ro" \
  -v "$script:/opt/check-deb-trixie.sh:ro" \
  debian:trixie \
  bash /opt/check-deb-trixie.sh
