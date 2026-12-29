"""Collect public test receipts; verify one candidate's native release evidence."""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import sys

OS = ('linux', 'macos', 'windows')
CURRENT, PREVIOUS = '3.50.4', '3.47.9'
WORKLOADS = ('warm_single', 'suite_edit', 'lib_edit', 'dashboard', 'warm_full', 'cold_single', 'cold_dashboard')
SCENARIOS = {'identical_startup', 'distinct_startup', 'eviction', 'client_cancellation', 'version_replacement', 'idle_shutdown_cleanup'}
LIMITS = {'connect': 500_000, 'ready': 3_000_000, 'shutdown': 3_000_000}
TESTS = {
    'hermetic': {
        'cli': ['--test', 'flutter_test', '--', 'direct_', 'daemon_', 'clean_refuses', 'ctrl_c',
                'forwards_original', 'flutter_option_values', 'admits_root_dev', 'rejects_stale_locations',
                'rejects_missing_graph', '--test-threads=1'],
        'clock_and_ipc': ['--lib', 'flutter_test::direct::daemon::tests'],
        'graph': ['--test', 'get_package_graph', '--', 'get_', 'warm_get'],
    },
    'live': {
        'parity': ['--test', 'flutter_test', '--', '--ignored', '--test-threads=1', '--skip',
                   'direct_live_hooks_bundle_data', 'direct_live_', 'daemon_live_'],
        'native_graph': ['--test', 'get_package_graph', 'flux_test_loads_the_asset_and_native_hook_with_sdk_and_warm_metadata', '--', '--ignored', '--exact'],
        'hook_data_direct_only': ['--test', 'flutter_test', 'hooks::direct_live_hooks_bundle_data_from_a_root_dev_dependency', '--', '--ignored', '--exact'],
    },
}
STOCK_HOOK_DATA = ['--test', 'flutter_test', 'release_hooks::release_live_stock_bundle_data_matches_direct', '--', '--ignored', '--exact']


def need(condition, message):
    if not condition:
        raise ValueError(message)


def read(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def write(path, value, mode='x'):
    with path.open(mode, encoding='utf-8') as stream:
        json.dump(value, stream, indent=2, ensure_ascii=True)
        stream.write('\n')


def integer(value, minimum=0):
    return type(value) is int and value >= minimum


def p95(values):
    return sorted(values)[(95 * len(values) + 99) // 100 - 1]


def paired_metrics(rounds, workload, mode, workers, kind):
    cold = workload.startswith('cold_')
    edit = workload in ('suite_edit', 'lib_edit')
    expected_count = 3 if cold else 11
    need(len(rounds) == expected_count, 'missing or excess measurement pairs')
    times = [[], []]
    for index, sample in enumerate(rounds):
        warmup = not cold and index == 0
        compiler = ('daemon_full' if mode == 'developer' else 'stateless') if cold or warmup else (
            ('daemon_incremental' if mode == 'developer' else 'stateless') if edit else 'disk')
        need(sample['warmup'] is warmup and sample['revision'] == (index % 2 if edit else 0)
             and sample['order'] == ('flux-first' if index % 2 else 'flutter-first'), 'incorrect pair order, revision or warmup')
        need(sample['parity'] is True and sample['fallbacks'] == 0 and sample['compiler'] == compiler,
             'invocation parity, fallback or compiler mode failed')
        elapsed = sample['elapsed_us']
        need(len(elapsed) == 2 and all(integer(time, 1) for time in elapsed), 'missing or invalid wall times')
        if not warmup:
            for side, time in enumerate(elapsed):
                times[side].append(time)
    medians = [statistics.median(samples) for samples in times]
    tails = [p95(samples) for samples in times]
    ratio = medians[0] / medians[1]
    minimum = None
    if kind == 'garage' and workers is None and (mode == 'developer' or not edit):
        minimum = {'warm_single': 2, 'suite_edit': 2, 'lib_edit': 2, 'warm_full': 1.25}.get(workload)
    return {'median_us': medians, 'p95_us': tails, 'speedup': ratio, 'minimum': minimum,
            'passed': minimum is None or ratio >= minimum}


def operation_metrics(samples, operation, limit):
    rows = [sample for sample in samples if sample['operation'] == operation]
    need(len(rows) >= 100, f'fewer than 100 {operation} observations')
    need(all(integer(sample['elapsed_us']) for sample in rows), f'invalid {operation} elapsed time')
    failures = sum(sample['ok'] is not True for sample in rows)
    timeouts = sum(sample['timeout'] is True for sample in rows)
    tail = p95([sample['elapsed_us'] for sample in rows])
    need(failures == timeouts == 0, f'{operation}: {failures} failures, {timeouts} timeouts')
    need(tail <= limit, f'{operation} p95 {tail} us exceeds {limit} us')
    return {'p95_us': tail, 'observations': len(rows), 'timeouts': timeouts}


def positive_text(obj, *keys):
    return all(isinstance(obj[key], str) and bool(obj[key].strip()) for key in keys)


def sdk(obj, version):
    need(obj['flutter'] == version and positive_text(obj, 'dart', 'framework_revision', 'engine_revision'),
         'missing exact Flutter/Dart SDK identity')
    return obj['flutter'], obj['dart'], obj['framework_revision'], obj['engine_revision']


def host(obj, os):
    need(obj['os'] == os and positive_text(obj, 'arch', 'release', 'cpu')
         and integer(obj['memory_bytes'], 1) and integer(obj['available_parallelism'], 1), 'missing native host/hardware identity')
    return obj


def check_hook_observations(settings, flutter, flux):
    key = 'packages/qualification_data/qualified.txt'
    state = settings['enable-dart-data-assets']
    need(settings['enable-native-assets'] == '(Not set)' and state in ('(Not set)', '(Not set) (Unavailable)'),
         'unknown or overridden stock asset settings')
    enabled = state == '(Not set)'
    types = ['code_assets/code', 'data_assets/data'] if enabled else ['code_assets/code']
    for hook in (flutter, flux):
        config = hook['input']['config']
        need(hook['input']['package_name'] == 'qualification_data' and config['linking_enabled'] is False
             and config['build_asset_types'] == types, 'hook input disagrees with stock asset settings')
        output, lookup = hook['output'], hook['lookup']
        need(output['status'] == 'success' and output.get('assets_for_build', []) == []
             and output.get('assets_for_linking', {}) == {}, 'hook failed or routed unexpected assets')
        assets = output.get('assets', [])
        need(lookup['key'] == key and lookup['listed'] is enabled, 'wrong hook asset manifest entry')
        if enabled:
            need(len(assets) == 1 and assets[0]['type'] == 'data_assets/data', 'missing hook data output')
            asset = assets[0]['encoding']
            need(asset['package'] == 'qualification_data' and asset['name'] == 'qualified.txt'
                 and positive_text(asset, 'file') and lookup['variants'] == [key] and lookup['error'] is None
                 and lookup['contents'] == 'data from a root dev dependency', 'invalid bundled hook asset')
        else:
            need(assets == [] and lookup['variants'] is None and lookup['contents'] is None
                 and isinstance(lookup['error'], str)
                 and lookup['error'].startswith(f'Unable to load asset: "{key}".\nThe asset does not exist'),
                 'unavailable hook asset did not produce a verified missing-key lookup')


def check_stock_invocation(proof):
    suite = 'test/widget_test.dart'
    need(proof['version'] == 1 and proof['route'] == 'direct' and proof['compiler'] == 'stateless'
         and proof['exit_code'] == 0 and proof['recoveries'] == 0 and proof['hook_launches'] == ['qualification_data']
         and proof['selected'] == [{'path': suite, 'configuration': None}] and proof['uncompiled'] == []
         and proof['worker_launches'] == [suite] and proof['cases'] == [
             {'suite': suite, 'name': 'matches stock hook data availability', 'outcome': 'passed'}],
         'missing successful direct stock hook comparison')


def hook_receipts(directory, data):
    def artifact(ext):
        return directory / f'release-stock-hook-data.{ext}'

    receipt = read(artifact('json'))
    raw = read(directory / 'sdk.json')
    need(raw['channel'] == 'stable' and positive_text(data, 'arch')
         and all(receipt['sdk'][key] == raw[key] for key in
                 ('channel', 'frameworkVersion', 'dartSdkVersion', 'frameworkRevision', 'engineRevision'))
         and sdk(data, raw['frameworkVersion']) == (raw['frameworkVersion'], raw['dartSdkVersion'],
                                                  raw['frameworkRevision'], raw['engineRevision']),
         'stock comparison used a different SDK')
    need(all(re.fullmatch('[0-9a-f]{64}', receipt[key]) for key in ('flux_binary_sha256', 'fixture_sha256'))
         and artifact('pubspec.lock').stat().st_size > 0, 'missing stock binary, fixture or lockfile')
    commands = receipt['commands']
    need(commands['flutter'] == ['test', '--no-pub', '--reporter', 'json', 'test/widget_test.dart']
         and commands['flux'] == ['-C', commands['flux'][1], '-v', 'test', 'test/widget_test.dart'],
         'unexpected stock comparison commands')
    check_hook_observations(receipt['settings'], receipt['flutter'], receipt['flux'])
    check_stock_invocation(read(artifact('flux.json')))
    reference = [json.loads(line) for line in artifact('flutter.jsonl').read_text(encoding='utf-8').splitlines() if line]
    need(artifact('flutter.exit').read_text(encoding='utf-8').strip() == 'Some(0)' and reference
         and reference[0]['type'] == 'start' and reference[-1]['type'] == 'done' and reference[-1]['success'] is True
         and [event['test']['name'] for event in reference if event['type'] == 'testStart' and event['test']['groupIDs']]
         == ['matches stock hook data availability'], 'missing or failed stock Flutter reference')
    direct_only = directory / 'hook-data-direct-only.flux.json'
    proof = read(direct_only)
    need(proof['route'] == 'direct' and proof['exit_code'] == 0 and proof['hook_launches'] == ['z_route', 'a_bundle'],
         'missing distinct direct-only hook evidence')
    files = [artifact(ext) for ext in ('json', 'pubspec.lock', 'flutter.jsonl', 'flutter.stderr', 'flutter.exit',
                                       'flux.json', 'flux.stdout', 'flux.stderr')]
    return {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in [*files, direct_only]}


def correctness(path, os, version, commit):
    data = read(path)
    kind = 'hermetic' if version is None else 'live'
    need(data['version'] == 1 and data['commit'] == commit and data['os'] == os and data['kind'] == kind and data['release'] is True,
         'wrong candidate, OS or correctness layer')
    expected = set(TESTS[kind]) | ({'stock_hook_data'} if kind == 'live' else set())
    need(data['checks'].keys() == expected, 'missing correctness checks (direct-only hook data is not stock parity)')
    for name, check in data['checks'].items():
        log = (path.parent / f'{name}.log').read_text(encoding='utf-8')
        results = re.findall(r'test result: ok\. (\d+) passed; 0 failed;', log)
        passed = sum(map(int, results))
        need(check['exit_code'] == 0 and check['passed_tests'] == passed and passed > 0,
             f'{name} did not pass native tests')
    if version is not None:
        need(data['checks']['stock_hook_data']['artifacts'] == hook_receipts(path.parent, data),
             'stock hook artifacts changed after collection')
        return sdk(data, version)
    return None


def races(path, os, commit):
    data = read(path)
    need(data['version'] == 1 and data['profile'] == 'release' and data['commit'] == commit and data['os'] == os,
         'wrong OS, commit, or scale for randomized races')
    rows = data['iterations']
    need(len(rows) == 100 and len({row['seed'] for row in rows}) == 100, 'need 100 distinct randomized seeds')
    seeds = [json.loads(line) for line in (path.parent / 'seeds.jsonl').read_text(encoding='utf-8').splitlines()]
    need(seeds == [{key: row[key] for key in ('iteration', 'seed', 'scenario')} for row in rows], 'seed ledger does not match results')
    scenarios = Counter()
    for index, row in enumerate(rows):
        scenarios[row['scenario']] += 1
        raw = path.parent / 'races-raw' / str(index)
        need(row['iteration'] == index and integer(row['seed']) and row['passed'] is True and row['owner_pids']
             and read(raw / 'result.json') == row and bool((raw / 'pids.log').stat().st_size), 'a seeded race failed or lacks process evidence')
    need(scenarios.keys() == SCENARIOS and min(scenarios.values()) >= 16, 'missing lifetime race families')
    return {'os': os, 'iterations': len(rows), 'scenarios': dict(scenarios)}


def benchmark(path, kind, os, commit, independent_sdk):
    data = read(path)
    need(data['version'] == 1 and data['kind'] == kind and data['commit'] == commit, 'wrong candidate, fixture or benchmark scale')
    actual_sdk = sdk(data, CURRENT)
    if independent_sdk is not None:
        need(actual_sdk == independent_sdk, 'benchmark SDK does not match native parity SDK')
    machine = host(data['host'], os)
    need(data['profile'] == ('controlled-reference' if kind == 'garage' else 'public'), 'wrong benchmark host profile')
    need(data['default_flux_workers'] == min(machine['available_parallelism'], 16)
         and data['equal_workers'] == max(1, machine['available_parallelism'] // 2), 'incorrect workers comparison')
    revision = data['fixture_revision']
    need((kind == 'public' and revision == commit) or (kind == 'garage' and re.fullmatch(r'8bb755f7f1e[0-9a-f]{29}', revision)), 'unpinned fixture revision')
    remaining = {(workload, mode, count) for workload in WORKLOADS for mode in ('developer', 'stateless') for count in (None, data['equal_workers'])}
    sanitized = []
    for row in data['rows']:
        name, mode, workers = row['name'], row['mode'], row['workers']
        need((name, mode, workers) in remaining, 'unexpected or duplicate workload/mode/concurrency row')
        remaining.remove((name, mode, workers))
        expected_suites = {'dashboard': 12, 'cold_dashboard': 12, 'warm_full': 145} if kind == 'garage' else {'dashboard': 2, 'cold_dashboard': 2, 'warm_full': 3}
        need(row['suites'] == expected_suites.get(name, 1), 'wrong suite selection size')
        summary = paired_metrics(row['rounds'], name, mode, workers, kind)
        need(all(row[key] == value for key, value in summary.items()) and row['passed'] is summary['passed'],
             'recorded statistics do not agree with the raw pairs')
        concurrency = 'default' if workers is None else 'equal'
        stem = f'{name}-{mode}-{concurrency}'
        need(read(path.parent / f'{stem}.json') == row, 'missing workload artifact')
        raw = path.parent / stem
        for index, sample in enumerate(row['rounds']):
            for side, runner in enumerate(('flutter', 'flux')):
                report = read(raw / f'{index}-{runner}.sample.json')
                need(report == {'wall_us': sample['elapsed_us'][side], 'exit_code': 0,
                                'revision': sample['revision'], 'warmup': sample['warmup']}, 'raw invocation sample does not match aggregate')
                need((raw / f'{index}-{runner}.stdout').is_file() and (raw / f'{index}-{runner}.stderr').is_file(), 'missing invocation logs')
            proof = read(raw / f'{index}-flux.evidence.json')
            need(proof['version'] == 1 and proof['route'] == 'direct' and proof['compiler'] == sample['compiler']
                 and proof['recoveries'] == 0 and proof['exit_code'] == 0 and len(proof['selected']) == row['suites'], 'wrong raw Flux evidence')
            need(read(raw / f"reference-{sample['revision']}.exit.json") == 0
                 and (raw / f"reference-{sample['revision']}.jsonl").stat().st_size > 0, 'missing independent Flutter reference')
        sanitized.append({'kind': kind, 'os': os, 'host': machine, 'flutter': data['flutter'], 'dart': data['dart'],
                          'workload': name, 'suites': row['suites'], 'mode': mode, 'concurrency': concurrency,
                          'workers': workers, 'default_flux_workers': data['default_flux_workers'],
                          'fixture_revision': revision, 'minimum': summary['minimum'], 'median_us': summary['median_us'],
                          'p95_us': summary['p95_us'], 'speedup': summary['speedup'],
                          'raw_pairs_us': [sample['elapsed_us'] for sample in row['rounds'] if not sample['warmup']],
                          'parity': True, 'fallbacks': 0, 'passed': summary['passed']})
    need(not remaining, 'missing benchmark rows')
    return sanitized


def rss_total(sample, *, idle=False):
    frontends = sample['frontends']
    need(len(frontends) <= 1 and integer(sample['daemon_bytes'], 1)
         and all(integer(pid, 1) and integer(bytes_) for pid, bytes_ in frontends),
         'invalid combined RSS or multiple frontend processes')
    if idle:
        need(len(frontends) == 1 and frontends[0][1] > 0, 'idle RSS lacks a resident frontend')
    return sample['daemon_bytes'] + sum(bytes_ for _, bytes_ in frontends)


def sampled_peak(samples):
    peak, preceding_pid, retired = 0, None, set()
    for index, sample in enumerate(samples):
        peak = max(peak, rss_total(sample))
        if not sample['frontends']:
            preceding_pid = None
            continue
        (pid, bytes_), = sample['frontends']
        need(pid not in retired, 'frontend returned after zero RSS')
        if bytes_ == 0:
            # A retiring frontend can still be listed after releasing its resident pages.
            need(pid == preceding_pid and index + 1 < len(samples), 'zero RSS without an observed frontend retirement')
            retired.add(pid)
        preceding_pid = pid
    return peak


def lifecycle(path, idle_path, review_path, os, commit, independent_sdk):
    data, idle, review = map(read, (path, idle_path, review_path))
    identity = data['identity']
    need(identity['version'] == 1 and identity['commit'] == commit and data['profile'] == 'controlled', 'wrong commit or missing controlled-host run')
    need(independent_sdk is None or sdk(identity, CURRENT) == independent_sdk, 'lifecycle SDK does not match native parity SDK')
    sdk(identity, CURRENT)
    need(re.fullmatch('[0-9a-f]{64}', identity['flux_binary_sha256']), 'missing release binary identity')
    machine = host(identity['host'], os)
    need(not data['errors'], 'daemon failed an operation or failed to exit')
    need({sample['operation'] for sample in data['observations']} == LIMITS.keys(), 'missing or unexpected daemon operation')
    operations = {name: operation_metrics(data['observations'], name, limit) for name, limit in LIMITS.items()}
    for index in range(operations['shutdown']['observations']):
        proof = read(path.parent / f'operation-{index}.evidence.json')
        need(proof['version'] == 1 and proof['route'] == 'direct' and proof['compiler'] == 'daemon_full'
             and proof['recoveries'] == 0 and proof['exit_code'] == 0, 'shutdown observation lacks a real resident frontend')
    for name, measurement in operations.items():
        observed = data['operations'][name]
        need(observed['p95_us'] == measurement['p95_us'] and observed['samples'] == measurement['observations']
             and observed['timeouts'] == measurement['timeouts'] and observed['failures'] == 0 and observed['passed'] is True,
             'recorded lifecycle statistics do not agree with raw operations')
    memory = data['memory']
    need(memory['passed'] is True and memory['error'] is None and not memory['surviving_pids'], 'daemon/compiler process leak or incomplete memory test')
    need(integer(memory['edit_count'], 100) and integer(memory['selection_count'], 20), 'incomplete resident edit/selection memory workloads')
    checkpoints = memory['checkpoints']
    stages = [('initial', 0)] + [('edit', i) for i in range(1, memory['edit_count'] + 1)] + [('selection', i) for i in range(1, memory['selection_count'] + 1)]
    need([(point['stage'], point['index']) for point in checkpoints] == stages, 'missing memory checkpoints')
    idle_bytes = [rss_total(point['sample'], idle=True) for point in checkpoints]
    need(idle_bytes == [point['total_bytes'] for point in checkpoints], 'idle RSS has the wrong total')
    peak = memory['sampled_peak_bytes']
    need(memory['samples'] and max(max(idle_bytes), sampled_peak(memory['samples'])) == peak, 'missing or inconsistent raw peak RSS')
    need(idle['identity'] == identity and idle['passed'] is True and idle['production_idle_us'] == 600_000_000
         and integer(idle['compile_window_us']) and 600_000_000 <= idle['expired_us'] <= 603_000_000 + idle['compile_window_us'], 'missing real-time idle expiry on the same controlled host and binary')
    need(review['lifecycle_sha256'] == hashlib.sha256(path.read_bytes()).hexdigest()
         and review['result'] == 'no_confirmed_leak' and positive_text(review, 'reviewer', 'notes'), 'RSS trend requires review; a confirmed or unresolved leak blocks release')
    return {'os': os, 'host': machine, 'operations': operations, 'expired_us': idle['expired_us'],
            'sampled_peak_bytes': peak, 'initial_idle_bytes': idle_bytes[0], 'final_idle_bytes': idle_bytes[-1],
            'edit_count': memory['edit_count'], 'selection_count': memory['selection_count'], 'leak_review': review['result']}


def summary_markdown(commit, qualified, issues, rows, controls):
    lines = ['# Flutter runner qualification', '', f'Candidate: `{commit}`', '',
             '**QUALIFIED**' if qualified else '**NOT QUALIFIED**', '']
    if issues:
        lines += ['## Missing or failed gates', ''] + [f'- {issue}' for issue in issues] + ['']
    if rows:
        lines += ['## Paired CLI runs', '', '| Fixture / OS | Workload | Mode / workers | Median Flutter / Flux (ms) | p95 Flutter / Flux (ms) | Speedup | Gate |',
                  '|---|---|---|---:|---:|---:|---|']
        for row in rows:
            median = ' / '.join(f'{value / 1000:.2f}' for value in row['median_us'])
            tail = ' / '.join(f'{value / 1000:.2f}' for value in row['p95_us'])
            gate = 'advisory' if row['minimum'] is None else f'{row["minimum"]:g}×'
            if not row.get('passed', True):
                gate += ' missed'
            lines.append(f'| {row["kind"]} / {row.get("os", "")} | {row["workload"]} | {row["mode"]} / {row["concurrency"]} | {median} | {tail} | {row["speedup"]:.2f}× | {gate} |')
        lines += ['', 'Every listed invocation matched the independent Flutter reference; fallback count: 0.', '']
    if controls:
        lines += ['## Controlled daemon evidence', '']
        for row in controls:
            timings = ', '.join(f'{op} {stats["p95_us"] / 1000:.2f} ms' for op, stats in row['operations'].items())
            lines.append(f'- {row["os"]}: p95 {timings}; idle expiry {row["expired_us"] / 1_000_000:.3f} s. '
                         f'Sampled peak {row["sampled_peak_bytes"]:,} B, last idle {row["final_idle_bytes"]:,} B; no confirmed leak.')
        lines.append('')
    return '\n'.join(lines) + '\n'


def validate(args):
    issues, rows, controls, race_results = [], [], [], []
    paths = sorted(args.evidence.rglob('*.json'))

    def select(filename, predicate=lambda _: True):
        matches = []
        for path in paths:
            if path.name == filename and predicate(read(path)):
                matches.append(path)
        need(len(matches) == 1, 'missing or duplicate native artifact')
        return matches[0]

    def check(label, fn):
        try:
            return fn()
        except ValueError as error:
            issues.append(f'{label}: {error}')
        except (OSError, KeyError, TypeError, AttributeError, IndexError):
            issues.append(f'{label}: incomplete or invalid artifact')
        return None

    native_sdk = {}
    for os in OS:
        check(f'{os} hermetic correctness', lambda: correctness(select(f'correctness-{os}-hermetic.json'), os, None, args.commit))
        for version in (CURRENT, PREVIOUS):
            result = check(f'{os} Flutter {version} correctness', lambda: correctness(select(f'correctness-{os}-{version}.json'), os, version, args.commit))
            if version == CURRENT:
                native_sdk[os] = result
        result = check(f'{os} randomized lifetime races', lambda: races(select('races.json', lambda data: data['os'] == os), os, args.commit))
        if result:
            race_results.append(result)
        result = check(f'{os} public paired benchmark', lambda: benchmark(select('benchmark.json', lambda data: data['kind'] == 'public' and data['host']['os'] == os), 'public', os, args.commit, native_sdk[os]))
        if result:
            rows.extend(result)
        if not args.public_only:
            result = check(f'{os} controlled daemon evidence', lambda: lifecycle(select('lifecycle.json', lambda data: data['identity']['host']['os'] == os),
                           select('idle.json', lambda data: data['identity']['host']['os'] == os),
                           select('memory-review.json', lambda data: data['os'] == os), os, args.commit, native_sdk[os]))
            if result:
                controls.append(result)
    if not args.public_only:
        def garage():
            path = select('benchmark.json', lambda data: data['kind'] == 'garage')
            os = read(path)['host']['os']
            need(os in OS, 'unsupported controlled benchmark host')
            need(any(control['host'] == read(path)['host'] for control in controls),
                 'no matching controlled daemon evidence for the private reference benchmark host')
            return benchmark(path, 'garage', os, args.commit, native_sdk[os])
        result = check('private controlled garage workload', garage)
        if result:
            rows.extend(result)
            for row in result:
                if not row['passed']:
                    issues.append(f'{row["workload"]}/{row["mode"]} missed its {row["minimum"]:g}× threshold')
    public_passed = not issues
    if args.public_only:
        issues.append('Public-only run: private performance gates and controlled daemon evidence are not evaluated.')
    qualified = not issues
    args.summary.parent.mkdir(parents=True, exist_ok=True)
    args.summary.write_text(summary_markdown(args.commit, qualified, issues, rows, controls), encoding='utf-8')
    write(args.summary.with_suffix('.json'), {'version': 1, 'commit': args.commit, 'qualified': qualified,
                                           'issues': issues, 'benchmarks': rows, 'lifecycle': controls, 'races': race_results}, mode='w')
    print('qualified' if qualified else f'not qualified; see {args.summary.name}')
    return int(not (public_passed if args.public_only else qualified))


def collect(args):
    directory = args.output.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    runner_os = {'darwin': 'macos', 'win32': 'windows'}.get(sys.platform, sys.platform)
    tests = dict(TESTS[args.kind])
    data = {'version': 1, 'commit': args.commit, 'kind': args.kind, 'os': runner_os,
            'arch': platform.machine(), 'release': args.release, 'checks': {}}
    version = None
    if args.kind == 'live':
        raw_sdk = read(directory / 'sdk.json')
        version = raw_sdk['frameworkVersion']
        data.update(flutter=version, dart=raw_sdk['dartSdkVersion'], framework_revision=raw_sdk['frameworkRevision'], engine_revision=raw_sdk['engineRevision'])
        if args.release:
            tests['stock_hook_data'] = STOCK_HOOK_DATA
    profile = ['--release'] if args.release else []
    for name, cargo in tests.items():
        with (directory / f'{name}.log').open('x', encoding='utf-8') as log:
            result = subprocess.run(['cargo', 'test', '--locked', *profile, *cargo], stdout=subprocess.PIPE,
                                    stderr=subprocess.STDOUT, encoding='utf-8', errors='replace', check=False,
                                    env={**os.environ, 'FLUX_PARITY_ARTIFACT_DIR': str(directory)})
            log.write(result.stdout)
        print(result.stdout, end='', flush=True)
        passed = sum(map(int, re.findall(r'test result: ok\. (\d+) passed; 0 failed;', result.stdout)))
        data['checks'][name] = {'exit_code': result.returncode, 'passed_tests': passed}
    if 'stock_hook_data' in tests and all(check['exit_code'] == 0 for check in data['checks'].values()):
        data['checks']['stock_hook_data']['artifacts'] = hook_receipts(directory, data)
    write(directory / f'correctness-{runner_os}-{version or args.kind}.json', data)
    return int(not all(check['exit_code'] == 0 and check['passed_tests'] > 0 for check in data['checks'].values()))


def main():
    # Test output contains Unicode; Windows consoles default to a legacy code page.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding='utf-8', errors='replace')
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    verify = sub.add_parser('validate', help='validate downloaded public and local controlled evidence')
    verify.add_argument('evidence', type=Path)
    verify.add_argument('--commit', required=True)
    verify.add_argument('--summary', type=Path, required=True)
    verify.add_argument('--public-only', action='store_true', help='validate public jobs, never qualify a release')
    verify.set_defaults(run=validate)
    checks = sub.add_parser('collect', help='run and record native correctness checks')
    checks.add_argument('kind', choices=TESTS)
    checks.add_argument('output', type=Path)
    checks.add_argument('--commit', required=True)
    checks.add_argument('--release', action='store_true')
    checks.set_defaults(run=collect)
    args = parser.parse_args()
    if not re.fullmatch('[0-9a-f]{40}', args.commit):
        parser.error('expected the complete Flux commit SHA')
    return args.run(args)


if __name__ == '__main__':
    sys.exit(main())
