---
id: map-flutter-tools-orchestration
title: Map how flutter_tools orchestrates frontend_server and flutter_tester
labels:
  - wayfinder:research
status: closed
assignee: research-subagent
parent: ../MAP.md
blocked_by: []
blocks:
  - choose-orchestration-architecture
  - define-sdk-probing-and-fallback
---

## Question

Investigate the Flutter SDK source code (`/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/` and related compiler/bundle/engine files) to map exactly how `flutter test --no-pub` compiles and executes headless VM widget and unit tests:

- Exact artifact paths across macOS, Linux, and Windows (`frontend_server_aot.dart.snapshot`, `flutter_tester`, `flutter_patched_sdk`, `dartaotruntime`/`dart`).
- Exact CLI flags and stdin/stdout incremental compilation protocol for `frontend_server` (including `--incremental`, `--initialize-from-dill`, `--resident`, `--packages`, `--sdk-root`, `--target=flutter`, `--depfile`).
- Generated test bootstrap Dart file structure, `flutter_test_config.dart` discovery/chaining, and `package:test_core`/`package:test_api` JSON protocol or VM Service communication with `flutter_tester`.
- Exact `flutter_tester` launch arguments, asset/font bundle inputs (`AssetManifest`, `FontManifest`, `build/unit_test_assets`), golden comparator setup, and ICU/font data requirements.
- Known flag/path differences across recent Flutter 3.x releases and platforms.

## Resolution

Full primary-source report: [flutter-tools-orchestration.md](../research/flutter-tools-orchestration.md).

- **No hard blocker for direct Rust orchestration:** `flutter_tester` (`engine/src/flutter/shell/testing/tester_main.cc:564-638`) is a standalone headless engine shell taking a precompiled `.dill` as positional arg 0; it needs no `flutter_tools`.
- **Exact artifact layout across OS/arch:** `flutter_tools` invokes `bin/cache/dart-sdk/bin/dartaotruntime` + `bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot` (not the slightly different SHA-256 copy under `engine/<plat>/`), `bin/cache/artifacts/engine/<plat>/flutter_tester`, `icudtl.dat`, `impellerc` + `shader_lib/`, and `bin/cache/artifacts/engine/common/flutter_patched_sdk/`; macOS `arm64` and `x64` both map to `darwin-x64` (`artifacts.dart:185-190,721-738`).
- **`frontend_server` incremental protocol:** Driven via `--incremental` (no `--resident` flag) with `--sdk-root <dir/>`, `--target=flutter`, `--no-print-incremental-dependencies`, `--enable-asserts`, `--track-creation-locations`, `--initialize-from-dill`, `--enable-experiment=alternative-invalidation-strategy`, and `--verbosity=error`; stdin uses `compile`, `recompile <uri> <uuid> ... <uuid>`, `accept`, and `reset`, and stdout uses a `result <boundary>` two-phase state machine (`compile.dart:116-206,856-1208`). Note `--initialize-from-dill`, `--filesystem-root`, and `--filesystem-scheme` are accepted despite being omitted from `--help`.
- **Bootstrap, config, and test protocol:** `generateTestBootstrap` (`flutter_platform.dart:138-285`) emits a `// @dart=M.m` header, `const packageConfigLocation`, `LocalFileComparator`, and `RemoteListener.start(...)` over loopback WebSocket (`SERVER_PORT`) speaking JSON-encoded `stream_channel` `MultiChannel` envelopes; `findTestConfigFile` (`test_config.dart:17-37`) picks only the **nearest** `flutter_test_config.dart` up to `pubspec.yaml` and **never chains** configs.
- **Launch flags, env vars, and unlisted switches:** Pass `--icu-data-file-path` explicitly (otherwise `tester_main.cc:590-592` defaults to relative `"icudtl.dat"` and `FML_CHECK`-aborts); `FLUTTER_TEST=true`, `FONTCONFIG_FILE`, `UNIT_TEST_ASSETS`, and `APP_NAME` (asserted non-null by `_binding_io.dart:36`) must be set. `--non-interactive`, `--verify-entry-points`, and `--packages=...` are still passed by `flutter_tools` despite being absent from `switch_defs.h` and `flutter_tester --help`.
- **Assets, shaders, and fonts:** `build/unit_test_assets/` holds `StandardMessageCodec`-encoded `AssetManifest.bin` (note: `AssetManifest.json` removed in Flutter 3.x), `FontManifest.json`, `MaterialIcons-Regular.otf`, `NOTICES.Z`, and framework shaders (`ink_sparkle.frag`, `stretch_effect.frag`) compiled by `impellerc --sksl --runtime-stage-vulkan --iplr`. `--use-test-fonts` registers embedded Ahem; `--disable-asset-fonts` suppresses asset fonts unless explicitly loaded.
- **Key subtle invariants & bonus path:** `tester_main.cc` hardcodes a `2400×1800 @ 3.0` DPR viewport, `en_US`/`zh_CN` locales, single-threaded task runners (unless `--force-multithreading`), auto-exit on drained ports/microtasks, and `::exit(1)` on unhandled exceptions; `TestCompiler` kills/restarts `frontend_server` on any compile error and always sends `accept`+`reset` after copying `output.dill`. `flutter_tester` also exports C symbols (`LoadLibraryFromKernel`, `LookupEntryPoint`, `Spawn`, `ForceShutdownIsolate`) powering `--experimental-faster-testing` single-VM multi-shell runs (`tester_main.cc:469-560`, `runner.dart:605-789`).
- **3.x & platform differences:** Documented `frontend_server.dart.snapshot` → `frontend_server_aot.dart.snapshot`, `--observatory-port` → `--vm-service-port`, `--track-widget-creation` → `--track-creation-locations`, `AssetManifest.json` removal, Linux `FONTCONFIG_FILE` scope, and Windows `.exe` / `PATH` / exit-code / `impellerc` caveats.
