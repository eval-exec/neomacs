#!/usr/bin/env python3
"""List every place GNU Emacs C calls a Lisp function by name.

Usage: gnu-c-calls-into-lisp.py GNU_EMACS_SOURCE OUT.json

Scans src/*.c and src/*.m for calln/callN/safe_calln/CALLN(Ffuncall, Q...)
calls whose Q-symbol names a function defined in lisp/ rather than by a
C DEFUN.  Feeds docs/audit/gnu-c-calls-into-lisp.md.
"""
import re, os, sys, json, glob
G = sys.argv[1]
src = os.path.join(G, 'src')
# Q-symbol -> lisp name
qname = {}
for f in glob.glob(src + '/*.[ch]') + glob.glob(src + '/*.m'):
    for m in re.finditer(r'DEFSYM\s*\(\s*(Q\w+)\s*,\s*"([^"]+)"\s*\)', open(f, errors='replace').read()):
        qname[m.group(1)] = m.group(2)
# C-defined function names (DEFUN "name")
cdefs = set()
for f in glob.glob(src + '/*.[cm]'):
    for m in re.finditer(r'DEFUN\s*\(\s*"([^"]+)"', open(f, errors='replace').read()):
        cdefs.add(m.group(1))
# Lisp-defined function names
ldefs = set()
pat = re.compile(r'^\s*\((?:defun|defmacro|defsubst|cl-defun|cl-defgeneric|cl-defmethod|define-inline|defalias|define-minor-mode|define-derived-mode|define-globalized-minor-mode|fset)\s+\'?#?\'?([^\s()]+)', re.M)
for root, _, files in os.walk(os.path.join(G, 'lisp')):
    for fn in files:
        if fn.endswith('.el'):
            for m in pat.finditer(open(os.path.join(root, fn), errors='replace').read()):
                ldefs.add(m.group(1).strip("'"))
call_re = re.compile(r'\b(calln|call[0-8]|safe_calln|safe_call[0-9]?|call_debugger)\s*\(\s*(?:[^,()]*,\s*)?(Q\w+)')
funcall_re = re.compile(r'CALLN\s*\(\s*(Ffuncall|Fapply)\s*,\s*(Q\w+)')
sites = []
for f in sorted(glob.glob(src + '/*.[cm]')):
    for i, line in enumerate(open(f, errors='replace'), 1):
        for r in (call_re, funcall_re):
            for m in r.finditer(line):
                q = m.group(2)
                name = qname.get(q)
                if not name: continue
                kind = 'C' if name in cdefs else ('Lisp' if name in ldefs else 'other')
                sites.append(dict(file=os.path.basename(f), line=i, q=q, name=name, kind=kind, text=line.strip()))
json.dump(sites, open(sys.argv[2], 'w'), indent=1)
from collections import Counter
c = Counter(s['kind'] for s in sites)
print(c)
lisp = [s for s in sites if s['kind'] == 'Lisp']
print('lisp sites', len(lisp), 'distinct', len({s['name'] for s in lisp}))
for k in ('other',):
    print(k, sorted({s['name'] for s in sites if s['kind']==k}))
