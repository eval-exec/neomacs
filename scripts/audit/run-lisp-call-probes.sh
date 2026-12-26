#!/usr/bin/env bash
# Run the probes of docs/audit/gnu-c-calls-into-lisp-probes.el on GNU Emacs and
# on Neomacs, and print both results.
#
# Usage: run-lisp-call-probes.sh GNU_EMACS NEOMACS PROBES.el [ID...]
#
# Each probe is the form under a `;;; probe: ID' line.  It runs under
# `-Q --batch' with lexical-binding, stdin from /dev/null, and a 30 second
# kill timeout.  The last three output lines are kept, minus backtraces and
# the missing lexical-binding cookie warning.  With IDs, only those probes run.
set -euo pipefail
if [ $# -lt 3 ]; then
  echo "usage: $0 GNU_EMACS NEOMACS PROBES.el [ID...]" >&2
  exit 2
fi
gnu=$1 neo=$2 probes=$3
shift 3
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
awk -v dir="$dir" '/^;;; probe: / { out = dir "/" $3 ".el"; next } out { print > out }' "$probes"

run() {
  local emacs=$1 file=$2
  (cd /tmp && timeout -s KILL 30 "$emacs" -Q --batch \
     --eval '(setq lexical-binding t)' \
     --eval "(eval (car (read-from-string (concat \"(progn \" (with-temp-buffer (insert-file-contents \"$file\") (buffer-string)) \")\"))) t)" \
     </dev/null 2>&1 || true) \
    | grep -v '^ \|^$\|debug-early-backtrace\|^Warning\|^You can add\|^See \|^for more\|Missing .lexical-binding' \
    | tail -3 | tr '\n' ' ' | sed 's/ *$//'
}

for file in "$dir"/*.el; do
  id=$(basename "$file" .el)
  if [ $# -gt 0 ] && ! printf '%s\n' "$@" | grep -qx "$id"; then continue; fi
  g=$(run "$gnu" "$file")
  n=$(run "$neo" "$file")
  if [ "$g" = "$n" ]; then verdict=SAME; else verdict=DIFF; fi
  printf '%s %s\n  GNU: %s\n  NEO: %s\n' "$verdict" "$id" "$g" "$n"
done
