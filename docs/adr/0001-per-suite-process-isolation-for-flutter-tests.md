# Per-suite OS process isolation for Flutter tests

`flux test` guarantees one `flutter_tester` OS process per **Test Suite** by default across every test suite in a Flutter project, rather than combining multiple `*_test.dart` files into a single Dart isolate (`very_good_cli`-style bundling). Execution isolation is kept decoupled from compilation speedups (warm `frontend_server` and incremental `.dill` caching) so real Flutter widget tests retain 100% semantic parity with `flutter test`.

## Considered Options

- **Synthetic single-isolate bundling (rejected for v1)**: Combining multiple suites into one isolate breaks real widget tests across `TestWidgetsFlutterBinding` singletons, `TestDefaultBinaryMessenger` mock handlers (which Flutter 3.50.4 does not auto-clear despite its docstrings), `goldenFileComparator` mutations (including our own benchmark app `garage-app`), `HttpOverrides.global`, `async main()`, `--name` filtering, and nested `flutter_test_config.dart` scopes.
- **Unconditional multi-isolate reuse inside a single `flutter_tester` (deferred / conditional)**: Pure `Isolate.spawnUri` does not attach a Flutter engine shell (`dart:ui`), so multi-isolate widget execution requires undocumented internal C symbols (`Spawn`, `LoadLibraryFromKernel`, `LookupEntryPoint`) and shares OS process state (`Directory.current`, native/FFI globals, Skia memory, crash domain). This option is only reopened if phase profiling proves OS process startup alone blocks the ≥2× speedup target, and then only behind runtime symbol probing, an explicit opt-out flag for strict OS process isolation, and crash-only standalone retry.

## Consequences

- Every **Test Suite** in a Flutter project (widget or pure-Dart) runs with its own nearest `flutter_test_config.dart`, `FLUTTER_TEST=true`, `LocalFileComparator(Uri.file(<testPath>))`, and clean process/heap boundary.
- Performance architecture focuses first on eliminating `flutter_tools` overhead and reusing compiled kernel state rather than weakening suite isolation.
- Ordinary Dart test failures are never silently retried; if conditional multi-isolate mode is ever enabled, automatic standalone OS-process re-execution is restricted strictly to worker process crashes or unexpected exits.
