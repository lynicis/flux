---
id: profile-garage-app-flutter-test
title: Profile flutter test --no-pub phase breakdown on garage-app
labels:
  - wayfinder:task
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by: []
blocks:
  - choose-orchestration-architecture
---

## Question

Using a disposable copy of `/Users/lynicis/Projects/garage-app` (never dirtying the original checkout), measure where wall-clock time is spent during `flutter test --no-pub` across:

1. The README benchmark directory (`test/ui/features/dashboard/widgets/`, 67 tests) — cold (clean `build/`) vs warm repeat runs.
2. A single test file from that directory — warm repeat run and after a 1-line edit to a widget/test file.
3. Full `test/` suite (or a larger multi-directory slice) to observe scaling with test-file count.

Record millisecond phase breakdowns (`flutter_tools` startup, test discovery, asset/font bundle build, `frontend_server` compilation, `flutter_tester` process launch count & overhead, actual Dart test execution) and inventory what Flutter test features `garage-app` uses (`flutter_test_config.dart`, assets/fonts, goldens, `dart_test.yaml`, mocks, platform channels).

## Resolution

Profiled a 44 MB disposable copy of `/Users/lynicis/Projects/garage-app` at `8bb755f7f1e` on Apple M5 (10 cores, 16 GB RAM, macOS `27.3.1`, Flutter `3.50.4`, Dart `3.14.4`). Full tables and raw phase breakdowns live in the [full profiling report](../research/garage-app-profiling.md).

- **Headline wall-clock timings**:
  - `test/ui/features/dashboard/widgets/` (12 files, **69 tests** at HEAD vs 67 in README): **18,703 ms** first cold / **13,480 ms** cold `-v` / **7,731 ms** warm median (`7,647 ms` `-v`, `7,668 ms` `--reporter json`) / **13,182 ms** warm `--experimental-faster-testing` (**1.71× slower** than default warm because it rebuilds its 82 MB + 29 MB spawner dills).
  - Single pure widget (`vehicle_header_test.dart`): **1,945 ms** warm median (`1,925 ms` `-v`), **1,962 ms** 1-line test edit (`597 ms` compile), **1,894 ms** 1-line `lib/` edit (`577 ms` compile).
  - Single Drift/SQLite widget (`add_inspection_sheet_test.dart`): **2,930 ms** warm median (`3,125 ms` `-v`).
  - Full `test/` (**145 suites, 1,349 passed, 6 skipped, 0 failed**): **51,930 ms** `-v` / **49,070 ms** `--reporter json`.
- **Key bottlenecks**:
  - **Single-file overhead (~68% of `1,925 ms`)**: Dart VM startup (`245 ms`) + artifact/discovery/`xcrun` setup (`84 ms`) + hook check (`23 ms`) + unconditional `xcrun lipo/otool/install_name_tool/codesign` (`60 ms`) + wildcard asset check `#56466` (`91 ms`) + 68-plugin scan / `test_core` start (`98 ms`) + cold `frontend_server_aot` spawn loading 81 MB `cache.dill.track.dill` (`518–598 ms`) + shutdown (`182 ms`).
  - **12-file critical path**: One test (`UnverifiedEmailNudge an externally verified session clears the nudge after confirmation`) takes **4,148 ms** (`unverified_email_nudge_test.dart` total **4,912 ms**) and starts late at `t = 2,191 ms` because `package:test_core` defaults to `-j 5`. No runner can finish `dashboard/widgets/` faster than `4.91 s` without changing the test.
  - **Full `test/` scaling**: Serialized `frontend_server` compile consumes **28,615 ms** (`median 139 ms`, `max 1,108 ms`); default `-j 5` (half of 10 cores) leaves half the machine idle across **184,276 ms** combined `Run` time (`65,532 ms` `pid`→WS boot + `115,834 ms` test execution + `4,207 ms` teardown).
- **ADR-0001 verdict**: Per-suite OS process isolation does **not** block v1 speedups — eliminating wrapper overhead + keeping `frontend_server` warm yields **~2.6–2.9×** on single-file runs (`~670–750 ms`), LPT + higher concurrency reaches the `~5.0–5.3 s` floor on `dashboard/widgets/`, and 10 cores + faster/parallel compilation reaches `~20–26 s` on full `test/`. Reopen internal `Spawn` multi-isolate reuse only post-v1 if 100+ suite benchmarks show `~6.6 s` amortized boot blocking >2.5×.
- **Critical `garage-app` feature findings**:
  - **Native assets / Dart build hooks are required**: `sqlite3-3.9.3` (from `drift` / `drift_dev`) → `libsqlite3.dylib` (`1.8 MB`) and `objective_c-9.6.4` (from `shared_preferences_foundation` / `path_provider_foundation`) → `objective_c.dylib` (`252 KB`), taking `2,537 ms` cold and `60–67 ms` warm for `xcrun` relink/codesign; `NativeAssetsManifest.json` (`339 B`) is copied into `build/unit_test_assets/`.
  - **Also present**: `default-flavor: dev` (`-DFLUTTER_APP_FLAVOR=dev`), `uses-material-design: true`, `generate: true` + `l10n.yaml` (checked-in generated files), wildcard assets (`assets/data/`, `assets/illustrations/`), custom `Barlow` fonts, transitive package shaders (`packages/material_ui/shaders/ink_sparkle.frag`), 2 golden files (`screen_golden_test.dart` takes `15.8 s` alone), 39 `NativeDatabase.memory()` test suites, 9 `setMockMethodCallHandler` files, 17 `bdd_widget_test` acceptance suites, 68 plugins in `.flutter-plugins-dependencies`.
  - **Absent**: `flutter_test_config.dart` (0), `dart_test.yaml` (0), pure `package:test` suites (0/145), `HttpOverrides` (0), `@Tags`/`@Timeout`/`@TestOn` (0), `dart:ffi` (0).
