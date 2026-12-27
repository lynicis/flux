---
id: decide-isolation-vs-bundling
title: Decide test isolation vs bundling semantics
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - audit-test-bundling-and-isolate-reuse
blocks:
  - choose-orchestration-architecture
---

## Question

Informed by [Audit multi-suite test bundling and isolate reuse trade-offs](audit-test-bundling-and-isolate-reuse.md), what isolation contract must `flux test` guarantee between test files? Decide between per-file OS process isolation, per-file Dart isolate isolation inside a reused `flutter_tester`, or shared-isolate synthetic bundling (including how `flutter_test_config.dart` scopes, golden paths, `setUpAll`/`tearDownAll`, and static state behave, and whether opt-in/opt-out flags or automatic per-file retry on isolation failures are acceptable).

## Resolution

Informed by [Audit multi-suite test bundling and isolate reuse trade-offs](audit-test-bundling-and-isolate-reuse.md) ([full research report](../research/test-bundling-and-isolate-reuse.md)), recorded in [ADR 0001](../../../adr/0001-per-suite-process-isolation-for-flutter-tests.md), and reflected in root [GLOSSARY.md](../../../../GLOSSARY.md):

- **Default isolation contract — per-suite OS process isolation**: `flux test` guarantees one `flutter_tester` OS process per **Test Suite** by default, delivering 100% semantic parity with `flutter test` across `flutter_test_config.dart`, `goldenFileComparator`, `setUpAll`/`tearDownAll`, static/global state, `TestWidgetsFlutterBinding`, binary messenger mocks, `HttpOverrides.global`, `Directory.current`, and native crash boundaries. Speedups come from compilation reuse (`frontend_server` / incremental `.dill` caching) and parallel execution, decoupled from test execution isolation.
- **No synthetic single-isolate bundling in v1**: Opt-in or default single-isolate bundling (`very_good_cli`-style) is omitted completely from v1 due to irreconcilable widget-test parity failures (including `garage-app`'s `screen_golden_test.dart` mutating `goldenFileComparator` and Flutter 3.50.4's `TestDefaultBinaryMessenger` not auto-clearing mocks).
- **Uniform contract across every test suite in a Flutter project**: Pure-Dart unit tests and widget tests inside a Flutter project share the exact same isolation and config contract (nearest `flutter_test_config.dart`, `FLUTTER_TEST=true`, full per-suite isolation) with no weaker path for non-widget suites.
- **Conditional multi-isolate `flutter_tester` reuse (internal `Spawn` symbols)**: Kept out of the default plan unless [Profile flutter test --no-pub phase breakdown on garage-app](profile-garage-app-flutter-test.md) proves OS process startup alone blocks the ≥2× speedup goal. If triggered:
  - Allowed as the default fast path only when runtime probing confirms the required engine symbols and always paired with an explicit opt-out flag to force strict per-suite OS processes (flag name settled in [Design CLI targeting, flags, and reporter UX](design-cli-and-reporter-ux.md)).
  - **Crash-only standalone retry**: Automatically re-run affected suites in a fresh standalone `flutter_tester` OS process *only* when a shared worker process crashes or exits unexpectedly before reporting results; never silently retry ordinary Dart test failures.
- **Per-suite semantic parity details**:
  - `flutter_test_config.dart`: Nearest-ancestor lookup stopping at `pubspec.yaml` (matching `flutter_tools`'s `findTestConfigFile()`, never chaining nested configs).
  - `goldenFileComparator`: Initialized per **Test Suite** to `LocalFileComparator(Uri.file(<testPath>))` with `autoUpdateGoldenFiles` wired from `--update-goldens`.
  - `Platform.script`: Points to the generated per-suite **Test Bootstrap** `.dill` (matching standard `flutter test`).
