"""Actual nextest inventories and complete normal-case outcomes, without old counts."""
from pathlib import Path
import hashlib, json, re


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def listing_argv(argv):
    require(argv[:3] == ['cargo', 'nextest', 'run'], 'inventory requires plain nextest run argv')
    selected, index = [], 3
    value_flags = {'--test-threads', '--retries', '--no-tests', '--status-level', '--final-status-level',
                   '--success-output', '--failure-output'}
    while index < len(argv):
        flag = argv[index]
        if flag in value_flags:
            index += 2
        elif flag == '--no-fail-fast':
            index += 1
        else:
            selected.append(flag)
            index += 1
    return ['cargo', 'nextest', 'list', *selected, '--message-format', 'json']


def collect(task, root, target, out, env, run_waited, cleanup_passed):
    name = task['name'] + '-inventory'
    argv = listing_argv(task['argv'])
    with (out / (name + '.stdout')).open('wb') as so, (out / (name + '.stderr')).open('wb') as se:
        code, children = run_waited(argv, env, so, se, cwd=root, output=out, phase=name)
    require(code == 0 and cleanup_passed(children), name + ' command/children failed')
    data = json.loads((out / (name + '.stdout')).read_text())
    selected, ignored, excluded, binaries = [], [], [], []
    for binary_id, suite in data['rust-suites'].items():
        normal = []
        for test, case in suite['testcases'].items():
            row = [binary_id, test]
            if case['filter-match']['status'] != 'matches':
                excluded.append(row)
            elif case['ignored']:
                ignored.append(row)
            else:
                selected.append(row)
                normal.append(test)
        path = Path(suite['binary-path']).resolve()
        require(path.is_relative_to(target), 'test binary outside canonical target: ' + str(path))
        binaries.append({'binary_id': binary_id, 'path': str(path), 'sha256': sha(path),
                         'package': suite['package-name'], 'kind': suite['kind'], 'normal_selected': len(normal)})
    require(selected and len(set(map(tuple, selected))) == len(selected), 'empty/duplicate normal inventory')
    required = set(task.get('required_names', []))
    require(required <= {row[1] for row in selected}, 'required current cases absent: ' + repr(required - {row[1] for row in selected}))
    if task.get('guard_names'):
        actual = {row[1] for row in selected if row[1].startswith('emacs_core::architecture_test_scratch_guard_test::')}
        require(actual == set(task['guard_names']), 'source-derived guard49 inventory differs')
    if task.get('gui_software'):
        require(not ignored, 'unexpected ignored GUI tests')
        require(all('continuous_120hz_' in name or 'gpu_only_' in name for _, name in excluded), 'unexpected GUI exclusion')
        require({(b['package'], b['kind']) for b in binaries if b['normal_selected']} >=
                {('neomacs-gui-tests', 'lib'), ('neomacs-gui-tests', 'test')}, 'GUI binary coverage incomplete')
        require({'neomacs-gui-tests', 'neomacs-gui-tests::gui', 'neomacs-gui-tests::native_display'} <=
                {b['binary_id'] for b in binaries if b['normal_selected']}, 'GUI lib/gui/native_display coverage incomplete')
    result = {'argv': argv, 'rc': code, 'children': children, 'selected': selected, 'ignored': ignored,
              'excluded': excluded, 'binaries': binaries, 'selected_count': len(selected),
              'count_source': 'actual current nextest metadata; no historical count projection'}
    (out / (name + '.json')).write_text(json.dumps(result, indent=2) + '\n')
    return result


def outer_passes(inventory, text):
    """Fail-closed reader for pinned nextest human all-status/final-output mode.

    The live and final reporter ledgers each contain every case once. Captured
    output is data only after an explicit stdout/stderr delimiter; it is not a
    second reporter. This is native-only proposal code, not a format guarantee.
    """
    expected = set(map(tuple, inventory['selected']))
    count = inventory['selected_count']
    require(len(expected) == len(inventory['selected']) == count and count > 0,
            'invalid normal inventory identities/count')
    require(not inventory['ignored'] and not inventory['excluded'], 'ignored/excluded native contracts')
    binary_ids = [row['binary_id'] for row in inventory['binaries']]
    require(len(binary_ids) == len(set(binary_ids)) and set(binary_ids) == {pair[0] for pair in expected},
            'normal binary coverage differs from selected identities')
    binary_count = len(binary_ids)
    phase, captured = 'preamble', None
    live, final, streams = [], [], set()
    status = re.compile(r'^ {8}([A-Z][A-Z0-9_-]*(?: [A-Z]+)*) \[[^\]\r\n]+\] '
                        r'\(\s*(\d+)/(\d+)\) (\S+) (\S+)\s*$')
    summary = re.compile(r'^ {5}Summary \[[^\]\r\n]+\] (\d+) tests run: (.+)$')
    for number, line in enumerate(text.splitlines(), 1):
        where = ' at line ' + str(number)
        match = status.fullmatch(line)
        if match:
            require(phase in ('live', 'final'), 'outer status outside run' + where)
            label, ordinal, total, binary, case = match.groups()
            require(label == 'PASS', 'non-PASS outer status: ' + label + where)
            ledger = live if phase == 'live' else final
            pair = (binary, case)
            require(int(total) == count and int(ordinal) == len(ledger) + 1 <= count,
                    'duplicate/missing/out-of-order outer ordinal' + where)
            require(pair in expected and pair not in ledger, 'extra/duplicate outer identity' + where)
            if phase == 'final':
                require(pair == live[len(final)], 'final identity differs from live ordinal' + where)
            ledger.append(pair)
            captured, streams = None, set()
            continue
        # A malformed/unknown exact outer status must never become payload data.
        if re.match(r'^ {8}[A-Z][A-Z0-9_ -]*\s+\[', line):
            require(False, 'unknown/malformed outer status' + where)
        match = summary.fullmatch(line)
        if match:
            require(phase == 'live' and len(live) == count and set(live) == expected,
                    'summary before complete unique live ledger' + where)
            require(int(match[1]) == count and match[2] == str(count) + ' passed, 0 skipped',
                    'outer summary is not complete success' + where)
            phase, captured = 'final', None
            continue
        match = re.fullmatch(r'  (stdout|stderr) ───', line)
        if match:
            require(phase == 'final' and final, 'output delimiter outside final case' + where)
            stream = match[1]
            require(stream not in streams and not (stream == 'stdout' and streams),
                    'duplicate/out-of-order output delimiter' + where)
            streams.add(stream)
            captured = stream
            continue
        if re.fullmatch(r' Nextest run ID [0-9a-f-]{36} with nextest profile: default', line):
            require(phase == 'preamble', 'duplicate/out-of-order outer run header' + where)
            phase = 'starting'
            continue
        match = re.fullmatch(r'    Starting (\d+) tests across (\d+) binaries', line)
        if match:
            require(phase == 'starting' and int(match[1]) == count and int(match[2]) == binary_count,
                    'outer start does not match normal inventory' + where)
            phase = 'live'
            continue
        # Exact outer headers above terminate an output block. Nested statuses,
        # nested summaries and nested delimiters retain their four-space prefix.
        if captured is not None and (not line or line.startswith('    ')):
            continue
        if not line or line == '────────────':
            continue
        reporter_like = re.match(r'^\s*(?:[A-Z][A-Z0-9_ -]*\s+\[|Summary\s+\[|Nextest run ID|Starting \d+ tests)', line)
        require(phase == 'preamble' and not reporter_like, 'unframed/unknown reporter data' + where)
    require(phase == 'final' and len(live) == len(final) == count and set(final) == expected,
            'missing summary/live/final outer identities')
    return expected, live, final


def verify(inventory, text, summaries):
    # Legacy summaries argument stays API-compatible; the scoped reader owns
    # summary validation so a caller's global regex cannot select child output.
    expected, live, final = outer_passes(inventory, text)
    require(all(sha(row['path']) == row['sha256'] for row in inventory['binaries']), 'test binary changed during execution')
    return {'normal_selected': len(expected), 'distinct_passed': len(live), 'all_identities_match': True,
            'outer_live_passes': len(live), 'outer_final_passes': len(final),
            'ignored_not_executed': inventory['ignored'], 'excluded_not_executed': inventory['excluded']}
