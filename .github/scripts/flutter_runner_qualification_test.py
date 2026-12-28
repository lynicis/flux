import json
from pathlib import Path
from types import SimpleNamespace
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import flutter_runner_qualification as qualification


class ReleaseValidator(unittest.TestCase):
    def test_collect_runs_correctness_checks_with_the_requested_profile(self):
        commands = []

        def run(command, **_):
            commands.append(command)
            return subprocess.CompletedProcess(command, 0, stdout='test result: ok. 1 passed; 0 failed;\n')

        with tempfile.TemporaryDirectory() as temp:
            for release in (False, True):
                commands.clear()
                with mock.patch.object(qualification.subprocess, 'run', run):
                    outcome = qualification.collect(SimpleNamespace(
                        kind='hermetic', output=Path(temp) / f'out-{release}', commit='a' * 40, release=release))
                self.assertEqual(outcome, 0)
                self.assertEqual(len(commands), len(qualification.TESTS['hermetic']))
                for command in commands:
                    self.assertEqual(('--release' in command), release,
                                     f'cargo profile mismatch for --release={release}: {command}')

    def test_missing_native_evidence_is_not_a_successful_release(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            result = subprocess.run(
                [sys.executable, qualification.__file__, 'validate', str(root),
                 '--commit', 'a' * 40, '--summary', str(root / 'summary.md')],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('windows', (root / 'summary.md').read_text(encoding='utf-8'))
            self.assertFalse(json.loads((root / 'summary.json').read_text(encoding='utf-8'))['qualified'])

    def test_default_gates_do_not_average_away_a_slow_resident_edit(self):
        make = lambda flux: [
            dict(warmup=i == 0, revision=i % 2, order='flutter-first' if i % 2 == 0 else 'flux-first',
                 elapsed_us=[20, flux], compiler='daemon_full' if i == 0 else 'daemon_incremental',
                 parity=True, fallbacks=0) for i in range(11)
        ]
        self.assertEqual(qualification.paired_metrics(make(10), 'suite_edit', 'developer', None, 'garage')['speedup'], 2)
        self.assertFalse(qualification.paired_metrics(make(11), 'suite_edit', 'developer', None, 'garage')['passed'])
        self.assertIsNone(qualification.paired_metrics(make(11), 'suite_edit', 'developer', 2, 'garage')['minimum'])

    def test_speedup_divides_command_medians_not_the_median_of_pair_ratios(self):
        times = [(20, 10), (30, 100), (34, 2)] * 3 + [(30, 10)]
        pairs = [dict(warmup=i == 0, revision=0, order='flutter-first' if i % 2 == 0 else 'flux-first',
                      elapsed_us=sample, compiler='daemon_full' if i == 0 else 'disk', parity=True, fallbacks=0)
                 for i, sample in enumerate([(1, 1), *times])]
        stats = qualification.paired_metrics(pairs, 'warm_single', 'developer', None, 'garage')
        self.assertEqual(stats['speedup'], 3)
        self.assertEqual(stats['p95_us'], [34, 100])

    def test_advisory_timings_still_require_per_invocation_parity_and_all_pairs(self):
        pairs = [dict(warmup=False, revision=0, order='flutter-first' if i % 2 == 0 else 'flux-first',
                      elapsed_us=[15, 19], compiler='stateless', parity=True, fallbacks=0) for i in range(3)]
        with self.assertRaisesRegex(ValueError, 'pairs'):
            qualification.paired_metrics(pairs[:2], 'cold_single', 'stateless', None, 'public')
        pairs[1]['parity'] = False
        with self.assertRaisesRegex(ValueError, 'parity'):
            qualification.paired_metrics(pairs, 'cold_single', 'stateless', None, 'public')

    def test_late_samples_and_timeouts_count_towards_daemon_limits(self):
        connect = [dict(operation='connect', elapsed_us=480_000, ok=True, timeout=False) for _ in range(100)]
        connect[-6:] = [dict(operation='connect', elapsed_us=501_000, ok=True, timeout=False) for _ in range(6)]
        with self.assertRaisesRegex(ValueError, 'p95'):
            qualification.operation_metrics(connect, 'connect', 500_000)
        connect[-6:] = [dict(operation='connect', elapsed_us=490_000, ok=True, timeout=False) for _ in range(6)]
        connect[0].update(ok=False, timeout=True)
        with self.assertRaisesRegex(ValueError, 'timeout'):
            qualification.operation_metrics(connect, 'connect', 500_000)

    def test_private_paths_and_case_details_are_not_rendered_in_summary(self):
        table = qualification.summary_markdown(
            'a' * 40, False, ['missing windows evidence'],
            [{'kind': 'garage', 'workload': 'dashboard', 'mode': 'developer', 'concurrency': 'default',
              'median_us': [5000000, 5000000], 'p95_us': [6000000, 6000000], 'speedup': 1.0,
              'minimum': None, 'selection': '/private/sensitive.dart', 'cases': ['private case']}], [],
        )
        self.assertNotIn('sensitive.dart', table)
        self.assertNotIn('private case', table)
        self.assertIn('dashboard', table)


if __name__ == '__main__':
    unittest.main()
