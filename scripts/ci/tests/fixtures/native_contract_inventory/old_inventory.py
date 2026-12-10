"""Test-only frozen verifier regression oracle.

Original inventory module SHA256:
  e2bf3e93228c43a5c1040af7e3ac2c34868ad3f05aedc547ff634ec24da85d3b
The verify function below is copied exactly, including its historical defects.
Exact verify-function SHA256:
  e4685937e3272d3f46e2827f0cdb1a2832ce94d1fd68a75e0e31d56fdca14055
"""

from pathlib import Path
import hashlib
import re


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def verify(inventory, text, summaries):
    require(summaries, 'missing actual nextest summary')
    count, detail = summaries[-1]
    passed = re.match(r'(\d+) passed(?:,|$)', detail)
    require(passed and int(count) == int(passed[1]) == inventory['selected_count'], 'run/pass count differs from normal inventory')
    require(not re.search(r'\b[1-9]\d* failed', detail), 'failed cases present')
    actual = set()
    for line in text.splitlines():
        match = re.match(r'^\s*PASS\s+\[[^\]]*\]\s+(?:\(\s*\d+\s*/\s*\d+\s*\)\s+)?(\S+)\s+(\S+)\s*$', line)
        if match:
            actual.add((match[1], match[2]))
    expected = set(map(tuple, inventory['selected']))
    require(actual == expected, 'per-case PASS identities differ: missing=' + repr(sorted(expected-actual)[:20]) + ' extra=' + repr(sorted(actual-expected)[:20]))
    require(all(sha(row['path']) == row['sha256'] for row in inventory['binaries']), 'test binary changed during execution')
    return {'normal_selected': len(expected), 'distinct_passed': len(actual), 'all_identities_match': True,
            'ignored_not_executed': inventory['ignored'], 'excluded_not_executed': inventory['excluded']}
