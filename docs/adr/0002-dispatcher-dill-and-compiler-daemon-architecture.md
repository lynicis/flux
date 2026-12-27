# Shared Test Bootstrap .dill and per-project Compiler Daemon

To meet the [developer-loop speed target](../wayfinder/flutter-test-runner/tickets/prototype-rust-driver.md) while preserving [ADR 0001](0001-per-suite-process-isolation-for-flutter-tests.md)'s per-suite OS process isolation, `flux test` compiles all selected **Test Suites** into a single shared **Test Bootstrap** `.dill` via an auto-managed per-project **Compiler Daemon** (`frontend_server_aot` with transparent stateless fallback), then executes one isolated `flutter_tester` OS process per **Test Suite** over `package:test_api`'s `RemoteListener` WebSocket protocol. Compilation tracks transitive Dart dependencies from `frontend_server`'s own `+uri`/`-uri` output and [validates their contents](../wayfinder/flutter-test-runner/tickets/design-cache-layout-and-invalidation.md) without an OS file watcher. Flux schedules suites slowest-first across `min(available_parallelism, 16)` workers and builds assets/shaders incrementally in Rust with warm-cached native-assets hook reuse.

## Considered Options

- **Strictly stateless CLI (no Compiler Daemon)**: Eliminates daemon/IPC lifecycle complexity and avoids recompilation on validated cache hits, but a 1-line edit still pays to spawn `frontend_server_aot` and reload the kernel. The [prototype](../wayfinder/flutter-test-runner/research/garage-app-rust-driver.md) measured 1.96× on edits after restart versus 3.69× with a resident compiler.
- **Per-suite `.dill` compilation**: Matches `flutter test`'s compilation unit directly, but forces N serialized full-kernel writes on cold runs and wide `lib/` edits (`28.6 s` and `~23 GB` of disk I/O across 145 suites in `garage-app`, versus growing a shared `.dill` from 81 MB to 82 MB across 12 suites).
- **OS file-watcher invalidation (`FSEvents`/`inotify`)**: Adds dropped-event, atomic-rename, symlink, and watch-limit failure modes while still requiring validation in stateless/`--no-daemon` mode.
- **Global user-wide Compiler Daemon**: Enables a cross-repo memory ceiling behind one socket, but couples unrelated projects' crash domains, SDK versions, and `flux clean` lifecycles.
- **Custom Dart bootstrap protocol (`Declarer`/`Engine`) instead of `RemoteListener`**: Avoids WebSocket/`MultiChannel` framing in Rust, but couples more deeply to `test_api/src/backend/` internals and risks semantic drift from `flutter test`.

## Consequences

- Execution isolation remains 100% per-suite OS process (selected via `FLUX_TEST_SUITE`); Dart top-level state is lazy and `// @dart=` versions are per-library, so unused imported suites execute no code and all workers share one OS page-cached `.dill`.
- Compile errors under `test/` (single `*_test.dart` or shared test helpers) are isolated so healthy suites still run, whereas compile errors under `lib/` fail fast with compiler diagnostics.
- The **Compiler Daemon** is scoped solely to `frontend_server` (not `flutter_tester` workers) and degrades transparently to stateless compilation when `--no-daemon`, CI mode, or IPC errors apply.
- Daemon IPC/lifecycle and Rust asset/shader/native-hook pipelines remain separate design decisions.
