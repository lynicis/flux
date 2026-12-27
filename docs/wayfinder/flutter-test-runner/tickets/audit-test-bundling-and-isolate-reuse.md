---
id: audit-test-bundling-and-isolate-reuse
title: Audit multi-suite test bundling and isolate reuse trade-offs
labels:
  - wayfinder:research
status: closed
assignee: research-subagent
parent: ../MAP.md
blocked_by: []
blocks:
  - decide-isolation-vs-bundling
  - choose-orchestration-architecture
---

## Question

Investigate primary sources (Flutter SDK `packages/flutter_test/`, `packages/flutter_tools/lib/src/test/`, `very_good_cli` test optimization, Flutter's `--experimental-faster-testing` / test bundling efforts, and `flutter_tester` / Dart VM isolate lifecycle) to document the mechanics and real-world compatibility failure modes of:

- Synthetic single-entrypoint test bundling (combining multiple `*_test.dart` files into one compiled `.dill` / entrypoint).
- `frontend_server` `--initialize-from-dill`, incremental recompilation, and resident compilation.
- Reusing warm `flutter_tester` OS processes across multiple suites or spawning multiple Dart isolates inside one `flutter_tester` process.
- Concrete failure modes in real Flutter widget tests: global/static mutable state, `TestWidgetsFlutterBinding` singleton state, `setUpAll`/`tearDownAll` ordering, nested `flutter_test_config.dart` files, relative golden file paths (`goldenFileComparator`), `Directory.current`, `Platform.script`, `HttpOverrides`, timers/zones, and plugin mock handlers.

## Resolution

Full primary-source report: [test-bundling-and-isolate-reuse.md](../research/test-bundling-and-isolate-reuse.md).

- **Single-isolate bundling breaks real Flutter widget tests:** `very_good_cli`'s `bricks/test_optimizer` (`test/.test_optimizer.dart`) requires opt-outs (`--no-optimization`, `--exclude-optimization`, `skip_very_good_optimization`) and auto-disables for `--update-goldens`; its global `_TestOptimizationAwareGoldenFileComparator` breaks custom comparators (e.g., Alchemist), duplicate golden names, and new/missing goldens (`VeryGoodOpenSource/very_good_cli#1829`), alongside state/scaffolding mismatches (`#772`, `#773`) and concurrent CI/Melos races (`#947`).
- **Hidden `flutter_test` globals break multi-suite single-isolate parity:** `TestWidgetsFlutterBinding._instance` (`binding.dart:1249`), `TestDefaultBinaryMessengerBinding._instance` (`binding.dart:116`), `goldenFileComparator` (`goldens.dart:194`), `HttpOverrides.global` (`_binding_io.dart:27`), and `test_compat.dart:277`’s `_isTearDownForTestFileConfigured` are never fully reset across suites; `setUpAll`/`tearDownAll` scoping, `async main()`, `--name` filtering, and nested `flutter_test_config.dart` files (`test_config.dart:17-37`) also diverge.
- **Docstring bug caught in Flutter 3.50.4 `TestDefaultBinaryMessenger`:** Docstrings (`test_default_binary_messenger.dart:204,247,295,356,414`) claim mock handlers are cleared after each test, but `setMockMessageHandler` (`:218-226`) registers no teardown and `postTest()` (`binding.dart:2243-2251`) only clears `SystemChannels.accessibility` — leaking uncleaned plugin mocks across bundled suites (and risking overwrite of `'flutter/assets'`).
- **Flutter’s `--experimental-faster-testing` is multi-isolate, not single-isolate:** `runner.dart:607-789` compiles two wrapper `.dill`s (merged `package_config.json` with `package:ffi` + `package:test_core`) and spawns one lightweight engine/isolate per suite inside one `flutter_tester` via **undocumented internal C symbols** `LoadLibraryFromKernel`, `LookupEntryPoint`, and `Spawn` (confirmed exported via `nm -gU` in Flutter 3.50.4’s macOS `flutter_tester`).
- **`--experimental-faster-testing` has sharp limitations and active bugs:** It disables `-j/--concurrency`, `--enable-vmservice`, and `--ipv6` (`commands/test.dart:516-660`); Flutter 3.50.4 source has a hardcoded `Uri.file(..., windows: true)` bug (`runner.dart:320`), passes the unmerged `--packages` path (`runner.dart:748`), leaks `FontConfigManager` (`runner.dart:775`), and has open/tracked issues (`flutter/flutter#146603` open `ReceivePort` shutdown blockers, `#160685` timeouts, `#168268` mixed perf, `#190784` `package:` URI resolution failure).
- **Warm `frontend_server` preserves isolation while reusing compiled libraries:** `TestCompiler` (`test_compiler.dart:239-338`) serializes `recompile` → snapshot `output.dill` → `accept` → `reset` with `--initialize-from-dill`, grows the cached `.dill` whenever output is larger, and kills/restarts on compile errors; reusing unique temp listener paths leaks kernel entries into the accepted state.
- **Process/isolate trade-off for `flux test`:** Pure `Isolate.spawnUri` does **not** attach a Flutter engine shell (`dart:ui`), so multi-isolate widget execution in one `flutter_tester` requires internal `Spawn` symbols and still shares OS globals (`Directory.current`, native/FFI state, Skia/font memory, crash domain). Default to **one `flutter_tester` process per suite + warm `frontend_server` incremental kernel compilation** unless profiling proves OS process startup itself dominates.
