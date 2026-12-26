#!/usr/bin/env python3
"""List every place GNU Emacs C calls a Lisp function by name.

Usage:
  gnu-c-calls-into-lisp.py GNU_EMACS_SOURCE OUT.json
  gnu-c-calls-into-lisp.py --self-test

Scans src/*.c and src/*.m for calls whose callee is a Q-symbol:
  - calln (Qfoo, ...), callN (Qfoo, ...) and safe_calln (Qfoo, ...): the
    function is the first argument;
  - safe_call (N, Qfoo, ...): the function follows the argument count;
  - CALLN (Ffuncall, Qfoo, ...) and CALLN (Fapply, Qfoo, ...).
Each match is classified as Lisp when lisp/ defines the name, and as C when
the name has a DEFUN.  The whole file is matched, so a call wrapped across
lines is still found; the reported line is the line of the call's name.
Feeds docs/audit/gnu-c-calls-into-lisp.md.
"""
import collections
import glob
import json
import os
import re
import sys

CALL_PATTERNS = (
    re.compile(r'\b(calln|call[0-8]|safe_calln)\s*\(\s*(Q\w+)'),
    re.compile(r'\b(safe_call)\s*\(\s*[^,()]+,\s*(Q\w+)'),
    re.compile(r'\b(CALLN)\s*\(\s*(?:Ffuncall|Fapply)\s*,\s*(Q\w+)'),
)
DEFSYM = re.compile(r'DEFSYM\s*\(\s*(Q\w+)\s*,\s*"([^"]+)"\s*\)')
DEFUN = re.compile(r'DEFUN\s*\(\s*"([^"]+)"')
LISP_DEF = re.compile(
    r"^\s*\((?:defun|defmacro|defsubst|cl-defun|cl-defgeneric|cl-defmethod|"
    r"define-inline|defalias|define-minor-mode|define-derived-mode|"
    r"define-globalized-minor-mode|fset)\s+'?#?'?([^\s()]+)",
    re.M,
)


def read(path):
    with open(path, errors='replace') as f:
        return f.read()


def call_sites(text):
    """Yield (line, q_symbol, source_line) for each by-name call in TEXT."""
    line_starts = [0] + [m.end() for m in re.finditer('\n', text)]
    lines = text.split('\n')
    for pattern in CALL_PATTERNS:
        for m in pattern.finditer(text):
            # bisect by hand: the line holding the call's name.
            lo, hi = 0, len(line_starts) - 1
            while lo < hi:
                mid = (lo + hi + 1) // 2
                if line_starts[mid] <= m.start(1):
                    lo = mid
                else:
                    hi = mid - 1
            yield lo + 1, m.group(2), lines[lo].strip()


def census(gnu):
    src = os.path.join(gnu, 'src')
    c_files = sorted(glob.glob(src + '/*.c') + glob.glob(src + '/*.m'))
    headers = glob.glob(src + '/*.h')
    qname, cdefs, ldefs = {}, set(), set()
    for path in c_files + headers:
        text = read(path)
        qname.update(DEFSYM.findall(text))
        cdefs.update(DEFUN.findall(text))
    for root, _, files in os.walk(os.path.join(gnu, 'lisp')):
        for name in files:
            if name.endswith('.el'):
                for m in LISP_DEF.finditer(read(os.path.join(root, name))):
                    ldefs.add(m.group(1).strip("'"))
    sites = []
    for path in c_files:
        for line, q, text in call_sites(read(path)):
            name = qname.get(q)
            if name is None:
                continue
            kind = 'C' if name in cdefs else 'Lisp' if name in ldefs else 'other'
            sites.append(dict(file=os.path.basename(path), line=line, q=q,
                              name=name, kind=kind, text=text))
    sites.sort(key=lambda s: (s['file'], s['line'], s['name']))
    return sites


def self_test():
    sample = (
        'x = calln (Qgui_set_selection, QPRIMARY, txt);\n'
        'y = CALLN (Ffuncall,\n'
        '           Qwrapped, arg);\n'
        'z = calln (\n'
        '  Qnext_line, a);\n'
        'w = safe_call (2, Qcounted, a, b);\n'
        'v = call_debugger (list2 (Qexit, val));\n'
    )
    got = sorted((line, q) for line, q, _ in call_sites(sample))
    want = [(1, 'Qgui_set_selection'), (2, 'Qwrapped'), (4, 'Qnext_line'),
            (6, 'Qcounted')]
    assert got == want, f'self-test: got {got}, want {want}'
    print('self-test passed')


def main(argv):
    if argv[1:] == ['--self-test']:
        self_test()
        return
    if len(argv) != 3:
        sys.exit(__doc__)
    sites = census(argv[1])
    with open(argv[2], 'w') as f:
        json.dump(sites, f, indent=1)
    print(collections.Counter(s['kind'] for s in sites))
    lisp = [s for s in sites if s['kind'] == 'Lisp']
    print('lisp sites', len(lisp), 'distinct', len({s['name'] for s in lisp}))
    print('other', sorted({s['name'] for s in sites if s['kind'] == 'other'}))


if __name__ == '__main__':
    main(sys.argv)
