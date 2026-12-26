#!/usr/bin/env bash
# Run the probes of docs/audit/gnu-c-calls-into-lisp-probes.el on GNU Emacs and
# on Neomacs, and print both results.
#
# Usage: run-lisp-call-probes.sh GNU_EMACS NEOMACS PROBES.el [ID...]
#
# Each probe is the form under a `;;; probe: ID' line.  It runs under
# `-Q --batch' with lexical-binding, stdin from /dev/null, and a 30 second
# kill timeout.  The verdict compares each run's stdout, its stderr and its
# exit status.  Only these are dropped: empty lines, the indented backtrace
# frames that follow an `Error: ' line, and the `debug-early-backtrace...done'
# line.  The summary shows the last four lines.  An ID is a full probe ID or
# its short form before the first `-' (`a01' for `a01-intp'); with IDs, only
# those probes run, and an unknown ID is an error.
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

# Map each requested ID to its full ID; check them all before running any.
full_id() {
  local id=$1 m
  [[ $id =~ ^[A-Za-z0-9_-]+$ ]] || return 1
  if [ -f "$dir/$id.el" ]; then printf '%s\n' "$id"; return; fi
  m=("$dir/$id"-*.el)
  [ ${#m[@]} -eq 1 ] && [ -f "${m[0]}" ] || return 1
  basename "${m[0]}" .el
}
selected=()
if [ $# -eq 0 ]; then
  for file in "$dir"/*.el; do selected+=("$(basename "$file" .el)"); done
else
  unknown=0
  for id in "$@"; do
    if full=$(full_id "$id"); then
      selected+=("$full")
    else
      echo "$0: unknown probe: $id" >&2
      unknown=1
    fi
  done
  [ "$unknown" = 0 ] || exit 2
fi

# run EMACS FILE: print the filtered stdout, a "stderr:" line, the filtered
# stderr, then a final "exit=N" line (137 is the timeout's SIGKILL).  The
# marker keeps a line printed to one stream from matching the other.
run() {
  local emacs=$1 file=$2 status=0
  (cd /tmp && timeout -s KILL 30 "$emacs" -Q --batch \
     --eval '(setq lexical-binding t)' \
     --eval "(eval (car (read-from-string (concat \"(progn \" (with-temp-buffer (insert-file-contents \"$file\") (buffer-string)) \")\"))) t)" \
     </dev/null >"$dir/out" 2>"$dir/err") || status=$?
  clean <"$dir/out"
  echo 'stderr:'
  clean <"$dir/err"
  printf 'exit=%d\n' "$status"
}

clean() {
  awk '/^Error: / { print; frames = 1; next }
       frames && /^  / { next }
       { frames = 0 }
       /^$/ || /^debug-early-backtrace\.\.\.done$/ { next }
       { print }'
}

summary() {
  tail -4 | tr '\n' ' ' | sed 's/ *$//'
}

for id in "${selected[@]}"; do
  file="$dir/$id.el"
  g=$(run "$gnu" "$file")
  n=$(run "$neo" "$file")
  if [ "$g" = "$n" ]; then verdict=SAME; else verdict=DIFF; fi
  printf '%s %s\n  GNU: %s\n  NEO: %s\n' "$verdict" "$id" \
    "$(printf '%s\n' "$g" | summary)" "$(printf '%s\n' "$n" | summary)"
done
