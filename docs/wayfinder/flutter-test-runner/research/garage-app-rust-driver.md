# Shared Flutter Test Bootstrap on garage-app

Evidence for [Prototype core Rust driver against garage-app](../tickets/prototype-rust-driver.md), not a release benchmark. **The resident compiler cleared 2× on the single-suite edit loop. Neither dashboard revision cleared 2×.**

## Measurements

Wall time in milliseconds on macOS arm64, Flutter 3.50.4, using fresh, separate exports of `garage-app` for Flutter and the Rust driver. The original 67-case revision was `bcb58941007`; `8bb755f7f1e` has 69 cases. Each dashboard selection contained 12 Test Suites. The single selection was `vehicle_header_test.dart` (two cases) on the original revision.

| Selection | Run | Flutter | Driver | Speedup | Driver compile + dependency check |
| --- | --- | ---: | ---: | ---: | ---: |
| Single | Cold | 9,738 | 6,498 | 1.50× | 3,667 |
| Single | Warm | 1,858 | 457 | 4.07× | 1 |
| Single | Edit, resident | 1,824 | 494 | 3.69× | 32 |
| Single | Edit, restart from disk | 1,837 | 937 | 1.96× | 478 |
| Dashboard, 67 | Cold | 12,743 | 12,121 | 1.05× | 4,036 |
| Dashboard, 67 | Warm | 7,682 | 5,483 | 1.40× | 2 |
| Dashboard, 67 | Edit, resident | 7,661 | 5,622 | 1.36× | 45 |
| Dashboard, 69 | Cold | 13,059 | 11,822 | 1.10× | 4,025 |
| Dashboard, 69 | Warm | 7,656 | 5,480 | 1.40× | 2 |
| Dashboard, 69 | Edit, resident | 7,796 | 5,584 | 1.40× | 77 |

Single-suite warm and edit rows are medians of three runs per mode; ratios divide medians. Other rows are single observations. On edits, the resident compiler saved 443 ms median driver time compared with a fresh compiler loading the previous kernel. The latter narrowly missed 2× in this sample, not proof that it always will.

The slowest Test Suite, `unverified_email_nudge_test.dart`, took 5,480 / 5,476 ms of the two warm dashboard runs. Its `tester.runAsync` awaits a real 4,100 ms delay at lines 126–130. That delay alone exceeds the entire 2× budgets (3,841 / 3,828 ms). With these baselines, eliminating all remaining compiler time cannot make either dashboard 2× faster without changing test behavior. Keep the delay in the measurement.

## What was verified

- `flutter test --no-pub --reporter json` supplied the reference. Compared sorted lists of suite filename, full test name and outcome, retaining duplicates. All 67 and all 69 passed on cold, repeat and edited runs. Each edit changed a test name on one line, so stale kernels would fail the comparison.
- A deliberately wrong widget expectation on the disposable single suite produced one failure, one pass and exit 1 on both sides. The driver printed the case name, expected one match, actual zero for `FLUX_MISSING_PLATE`, and `vehicle_header_test.dart:35:5`.
- The driver generated a shared Test Bootstrap, ran one `flutter_tester` process per suite, and used `RemoteListener` over loopback. Flutter used default concurrency; the driver used up to 10 workers and previous durations for slowest-first ordering. This compares the two configurations, not the compiler in isolation.
- Cold time includes the installed SDK's test hooks and bundle generation via a separate Dart helper (2,276 / 2,567 / 2,368 ms respectively). Both sides began without project build outputs. Offline package setup, compilation of the benchmark tools and snapshot creation were outside timing. SDK, package and OS caches were not flushed.
- Repeat timings are requests to a running Rust process with a fixed selection and unchanged assets. The restart comparison discarded the compiler, not the parent driver. No production daemon IPC, CLI restart, fresh asset validation, native Rust bundle builder, or cross-platform behavior was measured. This is not a speed claim about shipping `flux test`.

## Reproduce

The [throwaway benchmark](git://show/0c441b4079:docs/wayfinder/flutter-test-runner/prototype/bench.py) is on the **local-only** branch `prototype/flutter-test-runner-garage` at `0c441b4079`, not on the product branch. From the Flux checkout with that ref, a populated pub cache, `flux` on PATH and the reference SDK installed:

```sh
work=$(mktemp -d)
git worktree add --detach "$work/spike" prototype/flutter-test-runner-garage
python3 "$work/spike/docs/wayfinder/flutter-test-runner/prototype/bench.py" /path/to/garage-app
git worktree remove "$work/spike"
rmdir "$work"
```

The benchmark exports only fixture inputs with `git archive`, runs `flux get --offline` on the copies, and deletes them on exit. Pass `single`, `bcb58941007`, or `8bb755f7f1e` after the app path to select one workload.
