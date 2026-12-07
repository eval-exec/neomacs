#!/usr/bin/env bash
# Query in an owned subshell: even rejected GEN --version flushes LLVM counters.
neomacs_uninstrumented_version() (
  local binary="$1" version query_dir
  query_dir=$(mktemp -d "${TMPDIR:-/tmp}/neomacs-build-identity.XXXXXX") || return 1
  trap 'rm -rf -- "$query_dir"' EXIT
  if ! version=$(LLVM_PROFILE_FILE="$query_dir/version-%p.profraw" "$binary" --version); then
    echo "error: could not read shipping binary Build identity: $binary" >&2
    return 1
  fi
  if [[ $version == *'[profile-generate]'* ]]; then
    echo "error: PGO profile-generation instrumentation cannot be shipped or measured: $binary" >&2
    return 1
  fi
  printf '%s\n' "$version"
)

# Admission shared by shipping packagers, including --skip-build.
neomacs_require_uninstrumented_binary() {
  neomacs_uninstrumented_version "$1" >/dev/null
}
