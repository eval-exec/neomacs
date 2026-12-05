#!/usr/bin/env bash
# Verify Linux's observed decoder -> DMA-BUF -> wgpu presentation path.

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=./scripts/lib/build-identity.sh
source "$repo_root/scripts/lib/build-identity.sh"
neomacs_bin=${NEOMACS_BIN:-"$repo_root/target/release/neomacs"}
probe_el="$repo_root/test/neomacs/native-video-path-probe.el"
video_file=${1:-${NEOMACS_VIDEO_PROBE_FILE:-}}
probe_dir="$repo_root/target/neomacs-video-probe"

if [[ $(uname -s) != Linux ]]; then
    echo "error: this acceptance probe verifies Linux DMA-BUF import" >&2
    exit 2
fi
if [[ -z $video_file || ! -r $video_file ]]; then
    echo "usage: $0 VIDEO_FILE" >&2
    echo "       NEOMACS_VIDEO_PROBE_FILE=VIDEO_FILE $0" >&2
    exit 2
fi
if [[ ! -x $neomacs_bin ]]; then
    echo "error: shipping binary not found: $neomacs_bin" >&2
    echo "run: cargo xtask fresh-build --profile release" >&2
    exit 2
fi
if ! version_output=$(neomacs_uninstrumented_version "$neomacs_bin"); then
    echo "error: could not read the Neomacs Build identity" >&2
    exit 2
fi
mapfile -t build_lines < <(printf '%s\n' "$version_output" | grep '^Build: ')
build_line=${build_lines[0]-}
if [[ $version_output == *'[profile-generate]'* ]]; then
    echo "error: PGO profile-generation instrumentation cannot be used for native video acceptance" >&2
    exit 2
fi
if [[ ${#build_lines[@]} -ne 1 ||
      ! $build_line =~ ^Build:\ (release|release-pgo)\ \(profile-epoch\ ([0-9]+)\)\ for\ [^[:space:]]+([[:space:]].*)?$ ]]; then
    echo "error: native video probes require shipping release or release-pgo with profile-epoch >= 2" >&2
    echo "historical or missing profile epochs can denote the fast release profile; malformed identities are refused" >&2
    exit 2
fi
epoch=${BASH_REMATCH[2]}
if [[ $epoch == *[!0123456789]* ]]; then
    echo "error: malformed profile epoch must contain ASCII decimal digits" >&2
    exit 2
fi
# Compare bounded decimal strings before arithmetic, which would wrap u64 or
# interpret leading zeroes as octal in Bash. Match Rust's ASCII u64 admission.
epoch=${epoch#"${epoch%%[!0]*}"}
epoch=${epoch:-0}
if [[ ${#epoch} -gt 20 ||
      ( ${#epoch} -eq 20 && $epoch > 18446744073709551615 ) ]]; then
    echo "error: malformed profile epoch exceeds u64" >&2
    exit 2
fi
if [[ ${#epoch} -eq 1 && $epoch < 2 ]]; then
    echo "error: historical profile epoch can denote the fast release profile; shipping requires epoch >= 2" >&2
    exit 2
fi
if [[ -z ${DISPLAY:-} && -z ${WAYLAND_DISPLAY:-} ]]; then
    echo "error: a graphical session is required to submit the video frame" >&2
    exit 2
fi

mkdir -p "$probe_dir"
log_file="$probe_dir/linux-native-video.log"
result_file="$probe_dir/linux-native-video.result"

export NEOMACS_VIDEO_PROBE_FILE
NEOMACS_VIDEO_PROBE_FILE=$(realpath "$video_file")
export NEOMACS_VIDEO_PROBE_RESULT_FILE=$result_file
export RUST_LOG=${RUST_LOG:-info}

rm -f "$result_file"

echo "shipping binary: $neomacs_bin"
echo "video input: $NEOMACS_VIDEO_PROBE_FILE"
echo "probe log: $log_file"

set +e
timeout "${NEOMACS_VIDEO_PROBE_PROCESS_TIMEOUT:-30}" \
    "$neomacs_bin" -Q -l "$probe_el" >"$log_file" 2>&1
process_status=$?
set -e

if [[ -s $log_file ]]; then
    cat "$log_file"
fi
if [[ -s $result_file ]]; then
    cat "$result_file"
else
    echo "NEOMACS_VIDEO_PROBE_RESULT FAIL process-exited-without-result status=$process_status"
fi

[[ $process_status -eq 0 ]] &&
    grep -q '^NEOMACS_VIDEO_PROBE_RESULT PASS direct-yuv-dma-buf-zero-copy$' "$result_file"
