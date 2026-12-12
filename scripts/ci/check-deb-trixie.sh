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
#
# The GUI step has to prove a frame was presented. `neomacs-gui-ok` only
# means the evaluator ran. `neomacs-frame-presented` is a CI probe: the
# binary prints it once, on the first `queue().present` submission, only
# when NEOMACS_REPORT_FIRST_PRESENT=1. A missing renderer fails this step.
# `Depends: libegl1 | libvulkan1` installs one loader even when Recommends
# are off. The Mesa driver packages stay Recommends; Xvfb pulls the DRI
# driver, which is what lets llvmpipe paint in this container.
#
# The image is the library/debian:trixie index digest from 2026-11-24.
# Docker on the ubuntu-22.04-arm runner has not been exercised here; the
# first aarch64 release run is the proof.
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
  # CI probe. Unset, the binary does not print `neomacs-frame-presented`.
  export NEOMACS_REPORT_FIRST_PRESENT=1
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
  # The alternative Depends. apt installs the first one when neither is
  # already present. Checked before the harness, so Xvfb cannot be what
  # provided the loader.
  if ! dpkg-query -W -f '${Status}' libegl1 2>/dev/null | grep -q 'install ok installed' \
    && ! dpkg-query -W -f '${Status}' libvulkan1 2>/dev/null | grep -q 'install ok installed'; then
    echo "Depends did not install libegl1 or libvulkan1" >&2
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
    if grep -E 'could not be loaded|failed to load libxcb|Failed to load one of xlib|no GPU backend loaded|the GPU driver is present but broken' "$log"; then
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
  # -nw without a pty is another batch run. script(1) allocates a pty.
  # -e (util-linux on trixie) returns the child's status.
  local tty_eval="${eval_prefix}neomacs-tty-ok\n${eval_suffix}"
  local tty_quoted
  tty_quoted="$(printf '%q ' neomacs -nw --batch --eval "$tty_eval")"
  run_one tty neomacs-tty-ok \
    script -eqc "$tty_quoted" /dev/null
  # sit-for yields so the render thread can submit the first frame before
  # kill-emacs. The session marker alone does not prove that happened.
  local gui_eval
  gui_eval='(progn (sit-for 8) (princ "neomacs-gui-ok\n" '"'"'external-debugging-output) (kill-emacs 0))'
  local gui_log="/tmp/neomacs-gui.log"
  local gui_status=0
  timeout 120s xvfb-run -a neomacs --eval "$gui_eval" >"$gui_log" 2>&1 || gui_status=$?
  cat "$gui_log"
  if grep -E 'could not be loaded|failed to load libxcb|Failed to load one of xlib|no GPU backend loaded|the GPU driver is present but broken' "$gui_log"; then
    echo "FAIL: gui panicked or continued without a renderer" >&2
    exit 1
  fi
  if ! grep -F neomacs-gui-ok "$gui_log"; then
    echo "FAIL: gui did not reach neomacs-gui-ok (exit $gui_status)" >&2
    exit 1
  fi
  if ! grep -F neomacs-frame-presented "$gui_log"; then
    echo "FAIL: gui connected but did not present a frame (exit $gui_status)" >&2
    exit 1
  fi
  if [[ $gui_status -ne 0 ]]; then
    echo "FAIL: gui exited $gui_status after presenting a frame" >&2
    exit 1
  fi
  echo "OK: gui"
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
  debian:trixie@sha256:3cda3ca472ce45507a5109c6a3907093e24d9ae67d55954c9a07a45665dafba2 \
  bash /opt/check-deb-trixie.sh
