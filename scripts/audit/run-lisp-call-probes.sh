#!/usr/bin/env bash
# Run each probe in PROBE_DIR on GNU Emacs and on Neomacs, and print both
# results.  Usage: run-lisp-call-probes.sh GNU_EMACS NEOMACS PROBE_DIR
#
# A probe is one Elisp form file (docs/audit/gnu-c-calls-into-lisp-probes/).
# Each runs under `-Q --batch` with lexical-binding, stdin from /dev/null,
# and a 30 second kill timeout.  The last three output lines are kept,
# minus backtraces and the missing lexical-binding cookie warning.
set -euo pipefail
if [ $# -ne 3 ]; then
  echo "usage: $0 GNU_EMACS NEOMACS PROBE_DIR" >&2
  exit 2
fi
gnu=$1 neo=$2 dir=$(cd "$3" && pwd)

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
  g=$(run "$gnu" "$file")
  n=$(run "$neo" "$file")
  if [ "$g" = "$n" ]; then verdict=SAME; else verdict=DIFF; fi
  printf '%s %s\n  GNU: %s\n  NEO: %s\n' "$verdict" "$(basename "$file")" "$g" "$n"
done
