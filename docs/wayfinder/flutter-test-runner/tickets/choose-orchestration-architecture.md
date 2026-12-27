---
id: choose-orchestration-architecture
title: Choose compilation and engine orchestration architecture
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - map-flutter-tools-orchestration
  - audit-test-bundling-and-isolate-reuse
  - profile-garage-app-flutter-test
  - decide-isolation-vs-bundling
blocks:
  - prototype-rust-driver
  - design-cli-and-reporter-ux
---

## Question

Synthesizing [Map how flutter_tools orchestrates frontend_server and flutter_tester](map-flutter-tools-orchestration.md), [Audit multi-suite test bundling and isolate reuse trade-offs](audit-test-bundling-and-isolate-reuse.md), [Profile flutter test --no-pub phase breakdown on garage-app](profile-garage-app-flutter-test.md), and [Decide test isolation vs bundling semantics](decide-isolation-vs-bundling.md), lock the core execution architecture for Flutter `flux test`:

- Stateless direct Rust orchestration with on-disk incremental `.dill` & asset caching vs auto-managed resident background daemon (for `frontend_server` and/or warm `flutter_tester` workers).
- Compilation unit strategy (per-file vs batched/bundled entrypoint) and incremental recompilation flow.
- Engine execution and concurrency model (`flutter_tester` worker lifecycle and parallel scheduling).

## Resolution

Synthesizing [Map how flutter_tools orchestrates frontend_server and flutter_tester](map-flutter-tools-orchestration.md), [Audit multi-suite test bundling and isolate reuse trade-offs](audit-test-bundling-and-isolate-reuse.md), [Decide test isolation vs bundling semantics](decide-isolation-vs-bundling.md), and [Profile flutter test --no-pub phase breakdown on garage-app](profile-garage-app-flutter-test.md), recorded in [ADR 0002](../../../adr/0002-dispatcher-dill-and-compiler-daemon-architecture.md), and reflected in root [GLOSSARY.md](../../../../GLOSSARY.md):

- **Compiler lifecycle — per-project Compiler Daemon with stateless fallback**: Auto-manage one idle-timed **Compiler Daemon** process per project root holding `frontend_server_aot` warm in memory across invocations (eliminating the `~550 ms` cold 81 MB `.dill` reload on single-file edits). Keep the compiler behind a clean abstraction with transparent stateless fallback (and `--no-daemon` / CI auto-disable). Do *not* keep `flutter_tester` workers resident in v1.
- **Compilation unit — shared multi-suite Test Bootstrap `.dill` + per-suite OS processes**: Generate one multi-suite **Test Bootstrap** importing all selected **Test Suites** (and their nearest `flutter_test_config.dart`), compile **once** into a single `.dill` shared via OS page cache, and spawn one isolated `flutter_tester` OS process per **Test Suite** (selecting the target suite via `FLUX_TEST_SUITE`, initializing its `LocalFileComparator(Uri.file(<suitePath>))`, `autoUpdateGoldenFiles`, and nearest `flutter_test_config.dart`). Single-file runs are simply N=1.
- **Change detection & incremental compilation flow**: Omit `--no-print-incremental-dependencies` so `frontend_server` reports transitive `+uri`/`-uri` dependencies. [Design cache layout, invalidation, and flux clean integration](design-cache-layout-and-invalidation.md) supersedes the original `stat()`-only check. Pass changed URIs to `recompile`, then `accept` + `reset` on a stable bootstrap path. Kill and respawn `frontend_server` on any compile error rather than reusing corrupted state.
- **Compile-error isolation**: When the shared **Test Bootstrap** fails to compile, isolate errors under `test/` (drop directly implicated `*_test.dart` suites and bisect shared `test/` helper errors so healthy suites still compile and run), but fail fast with compiler diagnostics on errors under `lib/`.
- **`flutter_tester` execution harness**: Speak `package:test_api`'s `RemoteListener` (`MultiChannel` JSON) protocol directly over a loopback WebSocket from Rust (`SERVER_PORT`, `FLUTTER_TEST=true`, `APP_NAME`, `UNIT_TEST_ASSETS`, `--icu-data-file-path`, `--use-test-fonts`, `--disable-asset-fonts`, `FONTCONFIG_FILE`), terminating `flutter_tester` cleanly after suite completion and reporting unexpected pre-completion exits as suite crashes.
- **Concurrency & scheduling**: Default to `min(available_parallelism, 16)` concurrent `flutter_tester` OS processes (overridable via `-j`), scheduled **LPT (slowest-first)** using a lightweight local per-suite duration cache (falling back to deterministic path order on cold runs).
- **Pre-test bundle & native-assets boundary**: Build `AssetManifest.bin`, `FontManifest.json`, and `impellerc` shaders natively in Rust with proper incremental caching (fixing Flutter `#56466` wildcard rebuilds), and support warm-cached Dart native-assets hooks (`NativeAssetsManifest.json` + dylibs) with zero warm `xcrun` overhead so apps like `garage-app` stay on the fast path.
