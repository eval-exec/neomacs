#!/usr/bin/env bash
# Run the probes of docs/audit/gnu-c-calls-into-lisp-probes.el on GNU Emacs and
# on Neomacs, and print both results.
#
# Usage: run-lisp-call-probes.sh GNU_EMACS NEOMACS PROBES.el [ID...]
#
# Each probe is the form under a `;;; probe: ID' line.  It runs under
# `-Q --batch' with lexical-binding, stdin from /dev/null, and a 30 second
# kill timeout.  The verdict compares each run's exit status and its whole
# output, minus backtrace lines and the missing lexical-binding cookie
# warning; the summary shows the last three lines of that output.  With IDs,
# only those probes run;
# an unknown ID is an error.
set -euo pipefail
if [ $# -lt 3 ]; then
  echo "usage: $0 GNU_EMACS NEOMACS PROBES.el [ID...]" >&2
  exit 2
fi

# A path with a slash is resolved now, before each run changes to /tmp; a
# bare name is left to PATH.  Either way it must be an executable.
resolve() {
  local exe=$1
  if [[ $exe == */* ]]; then
    exe=$(realpath -e -- "$exe") || { echo "$0: no such file: $1" >&2; exit 2; }
  else
    exe=$(command -v -- "$exe") || { echo "$0: not on PATH: $1" >&2; exit 2; }
  fi
  [ -x "$exe" ] || { echo "$0: not executable: $exe" >&2; exit 2; }
  printf '%s\n' "$exe"
}
gnu=$(resolve "$1")
neo=$(resolve "$2")
probes=$(realpath -e -- "$3")
shift 3

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
awk -v dir="$dir" '/^;;; probe: / { out = dir "/" $3 ".el"; next } out { print > out }' "$probes"

# Every requested ID must name a probe; check them all before running any.
unknown=0
for id in "$@"; do
  if [ ! -f "$dir/$id.el" ]; then
    echo "$0: unknown probe: $id" >&2
    unknown=1
  fi
done
[ "$unknown" = 0 ] || exit 2

# run EMACS FILE: print the filtered output, then a final "exit=N" line
# (137 is the timeout's SIGKILL).
run() {
  local emacs=$1 file=$2 raw status
  status=0
  raw=$(cd /tmp && timeout -s KILL 30 "$emacs" -Q --batch \
          --eval '(setq lexical-binding t)' \
          --eval "(eval (car (read-from-string (concat \"(progn \" (with-temp-buffer (insert-file-contents \"$file\") (buffer-string)) \")\"))) t)" \
          </dev/null 2>&1) || status=$?
  printf '%s\n' "$raw" \
    | { grep -v -e '^ ' -e '^$' -e 'debug-early-backtrace' -e '^Warning' \
          -e '^You can add' -e '^See ' -e '^for more' -e 'Missing .lexical-binding' || true; }
  printf 'exit=%d\n' "$status"
}

summary() {
  tail -4 | tr '\n' ' ' | sed 's/ *$//'
}

for file in "$dir"/*.el; do
  id=$(basename "$file" .el)
  if [ $# -gt 0 ] && ! printf '%s\n' "$@" | grep -qxF -- "$id"; then continue; fi
  g=$(run "$gnu" "$file")
  n=$(run "$neo" "$file")
  if [ "$g" = "$n" ]; then verdict=SAME; else verdict=DIFF; fi
  printf '%s %s\n  GNU: %s\n  NEO: %s\n' "$verdict" "$id" \
    "$(printf '%s\n' "$g" | summary)" "$(printf '%s\n' "$n" | summary)"
done
