# How `flutter_tools` Orchestrates `frontend_server` and `flutter_tester`

**Reference SDK inspected:** Flutter `3.50.4` (`stable`, framework revision `fd84ba6db81a704a5cc59ea539c3ecc244c930b3`, engine revision `9cd60c2018612c4602571f959abc20236181c996`, Dart `3.14.4`) at `/opt/homebrew/share/flutter`.

All local citations below are relative to `/opt/homebrew/share/flutter/` unless stated otherwise (for example, `test_api-0.7.14` in the local pub cache).

---

## Executive Summary

- **Direct orchestration is fully viable:** `flutter_tester` is a standalone headless engine executable (`engine/src/flutter/shell/testing/tester_main.cc:564-638`) that accepts a compiled `.dill` kernel file as its first positional argument. It has zero dependency on `flutter_tools`.
- **Two-process core pipeline:** For standard unit/widget tests, `flutter_tools` runs (1) a single resident `dartaotruntime frontend_server_aot.dart.snapshot --incremental` compiler serialized behind a FIFO queue, and (2) one `flutter_tester` subprocess per test file communicating with `package:test`'s `RemoteListener` over a loopback HTTP→WebSocket JSON channel (`SERVER_PORT`).
- **Bootstrap + non-chaining config:** Each test file gets a generated `listener.dart` bootstrap (`generateTestBootstrap`) that imports the test file, optionally wraps `_testMain` in the **single nearest** `flutter_test_config.dart` (scanning stops at the first match or `pubspec.yaml`; configs are **not** chained), configures `LocalFileComparator`, and connects `RemoteListener.start(...)` to `ws://<host>:$SERVER_PORT`.
- **Hidden/unlisted flags exist on both sides:** `frontend_server` accepts `--initialize-from-dill`, `--assume-initialize-from-dill-up-to-date`, `--filesystem-root`, and `--filesystem-scheme` despite omitting them from `--help` (verified in snapshot strings and `compile.dart`). Conversely, `flutter_tools` still passes `--non-interactive`, `--verify-entry-points`, and `--packages=...` to `flutter_tester` even though none appear in `engine/src/flutter/shell/common/switch_defs.h` or `flutter_tester --help`.
- **Experimental single-VM multi-shell path exists in-tree:** `flutter_tester` exports C symbols `LoadLibraryFromKernel`, `LookupEntryPoint`, `Spawn`, and `ForceShutdownIsolate` (`tester_main.cc:469-560`), which `flutter_tools`'s `--experimental-faster-testing` uses to spawn multiple test shells inside one Dart VM isolate group.

---

## 1. Exact Artifact Paths Across Platforms

All paths are resolved by `CachedArtifacts` in `packages/flutter_tools/lib/src/artifacts.dart` relative to `<FLUTTER_ROOT>`.

### 1.1 Host Platform Directory Mapping

| Host OS & Arch | `HostPlatform.cliName` (`base/os.dart:631-663`) | Engine Artifact Subdir (`artifacts.dart:185-190`) | Executable Suffix (`artifacts.dart:109-111`) |
|---|---|---|---|
| macOS `x64` | `darwin-x64` | `darwin-x64` | *(none)* |
| macOS `arm64` | `darwin-arm64` | `darwin-x64` *(universal/host dir; see note)* | *(none)* |
| Linux `x64` | `linux-x64` | `linux-x64` | *(none)* |
| Linux `arm64` | `linux-arm64` | `linux-arm64` | *(none)* |
| Linux `riscv64` | `linux-riscv64` | `linux-riscv64` | *(none)* |
| Windows `x64` | `windows-x64` | `windows-x64` | `.exe` |
| Windows `arm64` | `windows-arm64` | `windows-arm64` | `.exe` |

> **macOS note:** `_enginePlatformDirectoryName` (`artifacts.dart:185-190`) explicitly maps `TargetPlatform.darwin` to `darwin-x64` regardless of CPU architecture. On this Apple Silicon host, `bin/cache/artifacts/engine/darwin-x64/flutter_tester`, `bin/cache/dart-sdk/bin/dart`, and `bin/cache/dart-sdk/bin/dartaotruntime` are all native `Mach-O 64-bit executable arm64` binaries (verified via `file`).

### 1.2 Artifact Path Table (Relative to `<FLUTTER_ROOT>`)

Let `<plat>` be `darwin-x64` (macOS), `linux-x64` / `linux-arm64` / `linux-riscv64` (Linux), or `windows-x64` / `windows-arm64` (Windows), and `<exe>` be `.exe` on Windows or empty elsewhere.

| Artifact | Exact Path | Source Citation |
|---|---|---|
| `dart` (JIT/CLI binary) | `bin/cache/dart-sdk/bin/dart<exe>` | `artifacts.dart:54,749-751,1425-1427` |
| `dartaotruntime` (runs AOT snapshots) | `bin/cache/dart-sdk/bin/dartaotruntime<exe>` | `artifacts.dart:57,749-751,1425-1427` |
| `frontend_server_aot.dart.snapshot` *(used by `flutter_tools`)* | `bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot` | `artifacts.dart:60,721-727` |
| `frontend_server_aot.dart.snapshot` *(duplicate in engine dir)* | `bin/cache/artifacts/engine/<plat>/frontend_server_aot.dart.snapshot` | Observed on disk (see gotcha below) |
| `flutter_tester` | `bin/cache/artifacts/engine/<plat>/flutter_tester<exe>` | `artifacts.dart:36,728-738` |
| `icudtl.dat` | `bin/cache/artifacts/engine/<plat>/icudtl.dat` | `artifacts.dart:45,731-738` |
| `flutter_patched_sdk` (debug/profile) | `bin/cache/artifacts/engine/common/flutter_patched_sdk/` | `artifacts.dart:688-695` |
| `flutter_patched_sdk_product` (release) | `bin/cache/artifacts/engine/common/flutter_patched_sdk_product/` | `artifacts.dart:688-695` |
| `platform_strong.dill` | `bin/cache/artifacts/engine/common/flutter_patched_sdk/platform_strong.dill` | `artifacts.dart:46,739-743` |
| `vm_outline_strong.dill` | `bin/cache/artifacts/engine/common/flutter_patched_sdk/vm_outline_strong.dill` | Observed in directory listing |
| `impellerc` (shader compiler) | `bin/cache/artifacts/engine/<plat>/impellerc<exe>` | `artifacts.dart:158,487-493` |
| `shader_lib/` (impellerc include dir) | `bin/cache/artifacts/engine/<plat>/shader_lib/` | `build_system/tools/shader_compiler.dart:221` |
| `libtessellator` | `bin/cache/artifacts/engine/<plat>/libtessellator.{dylib,so,dll}` | `artifacts.dart:160,170-180,487-493` |
| Material icon & Roboto fonts | `bin/cache/artifacts/material_fonts/` | `asset.dart:780-786`, `cache.dart:653` |
| Framework shader: ink sparkle | `packages/flutter/lib/src/material/shaders/ink_sparkle.frag` | `asset.dart:806-826` |
| Framework shader: stretch effect | `packages/flutter/lib/src/widgets/shaders/stretch_effect.frag` | `asset.dart:828-846` |
| Fontconfig temp file (`fonts.conf`) | `<TEMP>/flutter_test_fonts.XXXXXX/fonts.conf` | `test/font_config_manager.dart:16-30` |
| `sky_engine` package | `bin/cache/pkg/sky_engine/` | `artifacts.dart:155,472-478,794-796` |
| Dart SDK version file | `bin/cache/dart-sdk/version` | `dart/language_version.dart:25-27` |

**Local SDK observations (Flutter 3.50.4, `darwin-x64`):**
- `flutter_patched_sdk/` contains **only** `platform_strong.dill` (10.3 MB) and `vm_outline_strong.dill` (2.0 MB); there is no `lib/libraries.json` inside `flutter_patched_sdk/`.
- Both `bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot` and `bin/cache/artifacts/engine/darwin-x64/frontend_server_aot.dart.snapshot` are 18,740,144 bytes, yet their SHA-256 hashes differ (`52170d01...` vs `d3d91fc9...`) starting at byte offset 18,685,224 (near the end of the file). `flutter_tools` always invokes the `bin/cache/dart-sdk/bin/snapshots/` copy (`artifacts.dart:721-727`).
- `bin/cache/artifacts/engine/darwin-x64/` also contains `isolate_snapshot.bin` (11.6 MB), `vm_isolate_snapshot.bin` (0 bytes), `font-subset`, `gen_snapshot_arm64`, `gen_snapshot_x64`, `libpath_ops.dylib`, and `FlutterMacOS.xcframework`.

---

## 2. `frontend_server` CLI Flags and Incremental Stdin/Stdout Protocol

`flutter_tools` wraps `frontend_server` in two classes inside `packages/flutter_tools/lib/src/compile.dart`:
- `KernelCompiler` (`compile.dart:250-427`) — one-shot batch mode.
- `DefaultResidentCompiler` (`compile.dart:711-1226`) — persistent incremental mode, used by `TestCompiler` (`test/test_compiler.dart:99-340`).

### 2.1 Process Invocation

Unless a custom `--frontend-server-starter-path` is supplied (in which case `dart <starter>` is launched), `flutter_tools` executes (`compile.dart:946-957`):

```sh
<FLUTTER_ROOT>/bin/cache/dart-sdk/bin/dartaotruntime \
  <FLUTTER_ROOT>/bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot \
  <flags...>
```

### 2.2 Complete CLI Flags Used by `flutter test` (`DefaultResidentCompiler._compile`, `compile.dart:959-1002`)

| Flag | Passed for `flutter test`? | Notes / Citation |
|---|---|---|
| `--sdk-root <dir/>` | Always | Must end with `/` even on Windows (`compile.dart:759`). Value: `bin/cache/artifacts/engine/common/flutter_patched_sdk/`. |
| `--incremental` | Always | Starts interactive stdin/stdout server mode (`compile.dart:962`). |
| `--no-print-incremental-dependencies` | Always | Passed when `testCompilation == true` (`compile.dart:963`, `test_compiler.dart:226`). Suppresses `+uri`/`-uri` source lines in stdout. |
| `--target=flutter` | Always | `TargetModel.flutter` (`compile.dart:71,546,964`). |
| `--experimental-emit-debug-metadata` | Always | Emits debugger metadata (`compile.dart:968`). |
| `-D<key>=<value>` | Per define | User `--dart-define` entries (`compile.dart:969`). |
| `-Ddart.vm.profile=false` | Debug default | Added by `buildModeOptions(BuildMode.debug, dartDefines)` unless overridden (`compile.dart:210-217`). |
| `-Ddart.vm.product=false` | Debug default | Same (`compile.dart:214-215`). |
| `--enable-asserts` | Always (debug) | Added by `buildModeOptions(BuildMode.debug, ...)` (`compile.dart:216`). |
| `--output-dill <path>` | Always | For `TestCompiler`, `<TEMP>/flutter_test_compiler.XXXXXX/output.dill` (`test_compiler.dart:128-131`). |
| `--packages <path>` | Always | Project's `.dart_tool/package_config.json` (`compile.dart:976`). |
| `--track-creation-locations` | When `trackWidgetCreation` is true (default) | Kernel transformer for widget creation locations (`compile.dart:376,978`). |
| `--initialize-from-dill <path>` | Always | Warm seed dill: `build/test_cache/<md5-prefix>cache.dill.track.dill` (or without `.track.dill` if `!trackWidgetCreation`). See `test_compiler.dart:145-163` and `bundle.dart:19-52`. |
| `--assume-initialize-from-dill-up-to-date` | Optional | Passed only if `buildInfo.assumeInitializeFromDillUpToDate` is set (`compile.dart:983`). |
| `--filesystem-root <dir>` | Optional | Repeatable; maps multi-root scheme URIs (`compile.dart:980`). |
| `--filesystem-scheme <scheme>` | Optional | Default `null` for `tester`; `org-dartlang-app` for web (`compile.dart:569,981`). |
| `--source <uri>` + `-Dflutter.dart_plugin_registrant=<uri>` | Batch mode / if `dartPluginRegistrant` passed | In `DefaultResidentCompiler._compile` (`compile.dart:984-990`), adds registrant URI and `package:flutter/src/dart_plugin_registrant.dart`. **Quirk:** `TestCompiler` sets `checkDartPluginRegistry: true` without passing `dartPluginRegistrant` (`test_compiler.dart:283-291`), so `additionalSourceUri` is `null` in `DefaultResidentCompiler.recompile` (`compile.dart:834-836`). |
| `--native-assets <uri>` | Optional | Also sent via stdin `native-assets <uri>` (`compile.dart:991,1022-1025`). |
| `--platform <uri>` | Web / override only | Not passed for `tester`; inferred from `--sdk-root` (`compile.dart:545,992`). |
| `--verbosity=error` | Always | Suppresses non-error diagnostics (`compile.dart:994`). |
| `--enable-experiment=alternative-invalidation-strategy` | Always (non-web) | Injected unconditionally by `ResidentCompilerFactory.create` (`compile.dart:580-585`). |

**Batch-only flags (`KernelCompiler.compile`, `compile.dart:368-415`):**
- `--no-link-platform` (when `!linkPlatformKernelIn`)
- `--depfile <path>` (only when `fileSystemRoots` is empty)
- `--aot`, `--tfa`, `--target-os <os>` (for AOT builds)
- `--native-assets-only` (when `mainUri == null`)

**Note on `--resident` and `--help`:**
- `frontend_server` itself does **not** have a `--resident` CLI flag (that is a `dart run --resident` / `frontend_server_client` flag). `frontend_server` enters resident stdin/stdout mode whenever `--incremental` is passed with no positional entrypoint (`frontend_server --help` output).
- Running `dartaotruntime frontend_server_aot.dart.snapshot --help` prints `FormatException: Could not find an option named "--help"` followed by usage (exit code 1). Its usage text omits `--initialize-from-dill`, `--assume-initialize-from-dill-up-to-date`, `--filesystem-root`, `--filesystem-scheme`, and `--enable-experiment`, even though those option strings are present in the snapshot (verified via `strings` and `compile.dart:969-996`).

**Cached kernel filename digest (`bundle.dart:19-52`):**
`getDefaultCachedKernelPath` hashes `'<targetModel>;' + dartDefines.join() + extraFrontEndOptions.where(!startsWith('--enable-experiment=')).join()` with MD5, producing:
```text
<buildDir>/test_cache/[<md5hex>.]cache.dill[.track.dill]
```
where `<buildDir>` defaults to `build` (`build_info.dart:914-926`).

### 2.3 Stdin / Stdout Incremental Protocol

Implemented by `DefaultResidentCompiler` (`compile.dart:856-1208`) and `StdoutHandler` (`compile.dart:116-206`).

#### Client → Server (stdin, newline-delimited UTF-8)

1. **Initial compilation** (immediately after process spawn, `compile.dart:1022-1028`):
   ```text
   [native-assets <nativeAssetsYamlUri>]
   compile <scriptUri>
   ```
   `<scriptUri>` is a `package:` URI if inside workspace package roots, otherwise a multi-root or `file://` URI (`compile.dart:861-863`).
2. **Subsequent incremental compilations** (`compile.dart:879-908`):
   ```text
   [native-assets <nativeAssetsYamlUri>]
   recompile <mainUri> <uuidBoundaryKey>
   <invalidatedUri1>
   <invalidatedUri2>
   ...
   <uuidBoundaryKey>
   ```
   (Use `recompile-restart <mainUri> <uuidBoundaryKey>` for hot restart.)
3. **Commit / rollback / reset** (`compile.dart:1168-1197`):
   - `accept` — commit the last compilation's delta into the compiler's in-memory state (produces no stdout boundary response).
   - `reject` — roll back the last compilation (produces a stdout `result <key>` … `<key>` response with no sources).
   - `reset` — discard accepted incremental state so the next `recompile` emits a **full** kernel file (produces no stdout response).
   - `quit` — listed in `frontend_server` usage output; `flutter_tools` terminates via `server.kill()` instead (`compile.dart:1200-1208`). Note: `frontend_server` exits with code **253** when killed during shutdown (`compile.dart:1012-1017`).
4. **Expression compilation** (used for `--start-paused` debugging, `compile.dart:1066-1084`):
   ```text
   JSON_INPUT
   {"type":"COMPILE_EXPRESSION","data":{"expression":"...","definitions":[...],"definitionTypes":[...],"typeDefinitions":[...],"typeBounds":[...],"typeDefaults":[...],"libraryUri":"...","class":null,"method":null,"static":false}}
   ```

#### Server → Client (stdout, line-delimited UTF-8; stderr decoded permissively)

`StdoutHandler` (`compile.dart:116-190`) parses each response as a two-state machine:

```text
result <boundaryKey>
<diagnostic line 1>          # State: CollectDiagnostic
<diagnostic line 2>
<boundaryKey>                # Switches to CollectDependencies (ONLY if expectSources == true)
+<added_or_modified_uri>     # Skipped when --no-print-incremental-dependencies is set
-<removed_uri>
<boundaryKey> <outputFilename> <errorCount>
```

- When `expectSources == false` (used for `reject` and `COMPILE_EXPRESSION`), the first `<boundaryKey>` line terminates the response directly (`compile.dart:145-150`).
- If a bare `<boundaryKey>` line arrives with no trailing filename/errorCount, the output completes as `null` (`compile.dart:151-154`).
- `TestCompiler` (`test_compiler.dart:239-339`) enforces **strictly one compilation at a time** via `compilationQueue`, copies `output.dill` to `<listener>.dart.dill` for each test (so concurrent `flutter_tester` processes do not overwrite each other's dill), updates `build/test_cache/...` **only when `firstCompile || !testCache.existsSync() || testCache.lengthSync() < outputFile.lengthSync()`**, then sends **`accept` followed by `reset`** after every successful test compile. On any compilation failure (`outputPath == null || errorCount > 0`), it kills and discards the `frontend_server` process (`_shutdown()`) to avoid reusing corrupted compiler state.

---

## 3. Generated Test Bootstrap, `flutter_test_config.dart`, and Test Protocol

### 3.1 `flutter_test_config.dart` Discovery Rules (`test/test_config.dart:17-37`)

`findTestConfigFile(File testFile, Logger logger)`:
1. Starts at `testFile.parent`.
2. Walks upward (`directory = directory.parent`) while `directory.path != directory.parent.path`.
3. If `flutter_test_config.dart` exists in `directory`, records it and **`break`s immediately** (returns that single file).
4. Else if `pubspec.yaml` exists in `directory`, **`break`s immediately** (returns `null`).

**Invariant:** `flutter_test_config.dart` files are **never chained**. Only the nearest ancestor file up to (and including) the directory containing `pubspec.yaml` is imported.

### 3.2 Language Version Header (`dart/language_version.dart:48-100`)

Before generating the bootstrap, `_generateTestMain` (`flutter_platform.dart:836-857`) determines the test file's Dart language version (scanning leading `// @dart = M.m` comments outside block comments, falling back to `package_config.json`'s package `languageVersion`, then `bin/cache/dart-sdk/version`) and emits `// @dart=<major>.<minor>` at line 1 of the bootstrap.

### 3.3 Exact Generated Bootstrap Template (`generateTestBootstrap`, `flutter_platform.dart:138-285`)

For non-integration VM widget/unit tests (`flutterTestDep: true`, `integrationTest: false`), `flutter_tools` writes `<TEMP>/flutter_test_listener.XXXXXX/listener.dart` with the following exact structure:

```dart
// @dart=<major>.<minor>
import 'dart:async';
import 'dart:convert';  // flutter_ignore: dart_convert_import
import 'dart:io';  // flutter_ignore: dart_io_import
import 'dart:isolate';
import 'package:flutter_test/flutter_test.dart';
import 'package:test_api/backend.dart';
import 'package:stream_channel/stream_channel.dart';
import 'package:stack_trace/stack_trace.dart';

import '<testUrl>' as test;
// (If testConfigFile != null:)
import '<Uri.file(testConfigFile.path)>' as test_config;

const packageConfigLocation = '<packageConfigUri>';

/// Returns a serialized test suite.
StreamChannel<dynamic> serializeSuite(Function getMain()) {
  return RemoteListener.start(getMain);
}

Future<void> _testMain() async {
  await Future(test.main);
}

/// Capture any top-level errors (mostly lazy syntax errors, since other are
/// caught below) and report them to the parent isolate.
void catchIsolateErrors() {
  final ReceivePort errorPort = ReceivePort();
  // Treat errors non-fatal because otherwise they'll be double-printed.
  Isolate.current.setErrorsFatal(false);
  Isolate.current.addErrorListener(errorPort.sendPort);
  errorPort.listen((dynamic message) {
    // Masquerade as an IsolateSpawnException because that's what this would
    // be if the error had been detected statically.
    final IsolateSpawnException error = IsolateSpawnException(
        message[0] as String);
    final Trace stackTrace = message[1] == null ?
        Trace(const <Frame>[]) : Trace.parse(message[1] as String);
    Zone.current.handleUncaughtError(error, stackTrace);
  });
}

void main() {
  final String serverPort = Platform.environment['SERVER_PORT'] ?? '';
  final String server = 'ws://127.0.0.1:$serverPort'; // or ws://[::1]:$serverPort for IPv6
  StreamChannel<dynamic> testChannel = serializeSuite(() {
    catchIsolateErrors();
    goldenFileComparator = LocalFileComparator(Uri.parse('<testUrl>'));
    autoUpdateGoldenFiles = <true|false>;
    // If testConfigFile != null:
    return () => test_config.testExecutable(_testMain);
    // Else:
    return _testMain;
  });
  WebSocket.connect(server).then((WebSocket socket) {
    socket.map((dynamic message) {
      // We're only communicating with string encoded JSON.
      return json.decode(message as String);
    }).pipe(testChannel.sink);
    socket.addStream(testChannel.stream.map(json.encode));
  });
}
```

Key details in `flutter_platform.dart:183-211`:
- **`const packageConfigLocation` must keep its exact identifier** — Dart DevTools evaluates it at runtime.
- `await Future(test.main)` avoids analyzer errors if a user's `main()` is annotated `@doNotStore`.
- `LocalFileComparator` and `autoUpdateGoldenFiles` are initialized **before** `test_config.testExecutable(_testMain)` so `flutter_test_config.dart` can wrap or override `goldenFileComparator`.

### 3.4 Transport & `RemoteListener` JSON Protocol

#### Harness ↔ `flutter_tester` WebSocket (`flutter_tester_device.dart:86-88,274-284,342-352`)

1. The harness binds an `HttpServer` on loopback (`127.0.0.1` or `::1`), port `0` (ephemeral).
2. The port is passed via env var `SERVER_PORT`.
3. `flutter_tester` connects to `ws://127.0.0.1:$SERVER_PORT` (or `[::1]`) and upgrades to a WebSocket.
4. Every WebSocket text frame carries a JSON-encoded `MultiChannel` envelope (from `package:stream_channel`) wrapping `package:test_api`'s `RemoteListener` protocol (`test_api-0.7.14/lib/src/backend/remote_listener.dart:22-320`).

Core `RemoteListener` message types:
- **Harness → Worker:**
  - `{"type": "initial", "platform": ..., "metadata": ..., "asciiGlyphs": bool, "platformVariables": [...], "collectTraces": bool, "noRetry": bool, "allowDuplicateTestNames": bool, "foldTraceExcept": [...], "foldTraceOnly": [...], "path": "...", "ignoreTimeouts": bool}` (`remote_listener.dart:93-147`)
  - `{"type": "close"}` (`remote_listener.dart:97-100`)
  - `{"type": "suiteChannel", "name": "...", "id": <int>}` (`remote_listener.dart:102-106`)
  - On a test's virtual channel: `{"command": "run", "channel": <int>}` (`remote_listener.dart:257-261`) and `{"command": "close"}` (`remote_listener.dart:283-286`).
- **Worker → Harness:**
  - `{"type": "print", "line": "..."}` (`remote_listener.dart:61`)
  - `{"type": "loadException", "message": "..."}` (`remote_listener.dart:179`)
  - `{"type": "error", "error": <RemoteException>}` (`remote_listener.dart:191-200`)
  - `{"type": "success", "root": <Group>}` where each group contains `name`, `metadata`, `trace`, `location`, `setUpAll`, `tearDownAll`, `entries`, and each test contains `channel` ID (`remote_listener.dart:206-277`)
  - On a live test's virtual channel: `{"type": "state-change", "status": ..., "result": ...}`, `{"type": "error", "error": ...}`, `{"type": "message", "message-type": ..., "text": ...}`, and `{"type": "complete"}` (`remote_listener.dart:288-320`).

#### VM Service Communication (Optional: `--start-paused`, `--coverage`, `--enable-vmservice`)

When `enableVmService` is `true` (`commands/test.dart:747`), `flutter_tools`:
1. Launches `flutter_tester` with `--vm-service-port=0` (or explicit port if DDS disabled) instead of `--disable-vm-service`.
2. Scans `stdout` and `stderr` line-by-line with `kVMServiceMessageRegExp` (`vmservice.dart:48-50`):
   ```dart
   RegExp(r'The Dart VM service is listening on ((http|//)[a-zA-Z0-9:/=_\-\.\[\]]+)')
   ```
3. Optionally starts DDS forwarding to the detected URI (`flutter_tester_device.dart:177-191`) and connects via WebSocket to the VM Service protocol (used for coverage collection in `coverage_collector.dart` and expression compilation in `flutter_platform.dart:451-485`).

### 3.5 Experimental Single-VM Multi-Shell Path (`runner.dart:206-789`)

When `--experimental-faster-testing` is passed (with >1 non-web, non-integration test file), `flutter_tools` does **not** bind any WebSocket server or spawn one `flutter_tester` per test file. Instead it:
1. Merges the project's `package_config.json` with `flutter_tools`'s own (for `package:ffi` and `package:test_core`) into `build/isolate_spawning_tester/.dart_tool/package_config.json` (`runner.dart:211-259`).
2. Generates and compiles two dills: `child_test_isolate_spawner.dart` (imports every test file and its `flutter_test_config.dart`, dispatches on `PlatformDispatcher.instance.defaultRouteName`) and `root_test_isolate_spawner.dart` (runs `test_core`'s `executable.dart` directly on the root isolate).
3. Uses Dart FFI `@Native` bindings to C functions exported by `flutter_tester` itself (`engine/src/flutter/shell/testing/tester_main.cc:469-560`):
   - `LoadLibraryFromKernel(const char* path)`
   - `LookupEntryPoint(const char* uri, const char* name)`
   - `Spawn(const char* entrypoint, const char* route)` — calls `shell->Spawn(..., IsolateLaunchType::kExistingGroup, ...)` so each test gets a fresh Engine/Shell sharing one Dart VM isolate group.
   - `ForceShutdownIsolate()` — sets `Isolate._mayExit = true`.
4. Runs a single `flutter_tester --disable-vm-service ... root_test_isolate_spawner.dill` process (`runner.dart:736-789`).

*(This path is worth evaluating in later Flux architecture tickets because it avoids spawning N separate `flutter_tester` processes.)*

---

## 4. `flutter_tester` Launch Arguments, Environment, Assets, Fonts, and Goldens

### 4.1 Exact Launch Command (`flutter_tester_device.dart:90-124`)

```sh
<FLUTTER_ROOT>/bin/cache/artifacts/engine/<plat>/flutter_tester \
  --disable-vm-service \                      # OR: --vm-service-port=<0|port> [--start-paused] [--disable-service-auth-codes] [--disable-service-origin-check]
  [--ipv6] \                                  # Only if host is IPv6
  [--icu-data-file-path=<icudtlPath>] \       # Omitted by `flutter test`; tester defaults to "icudtl.dat"
  --enable-checked-mode \
  --verify-entry-points \                     # Not in switch_defs.h (see §6)
  --enable-software-rendering \               # Replaced by --enable-impeller when Impeller enabled
  --skia-deterministic-rendering \            # Omitted when Impeller enabled
  [--enable-flutter-gpu] \
  [--enable-dart-profiling] \
  --non-interactive \                         # Not in switch_defs.h (see §6)
  --use-test-fonts \
  --disable-asset-fonts \
  --packages=<package_config.json> \          # Not in switch_defs.h (see §6)
  [--flutter-assets-dir=<project>/build/unit_test_assets] \
  [...dartEntrypointArgs] \
  <path/to/compiled.dill>
```

**Important exit-code handling (`flutter_tester_device.dart:235-254,331-340`):**
- `flutter_tools` kills `flutter_tester` with `SIGKILL` (`-9`) after the test suite finishes over WebSocket.
- Non-Windows exit codes other than `-9` are reported as errors (`0`: "Did main() call exit()?", `1`: clean error, `-15`: SIGTERM, `-11`: SIGSEGV, `-6`: SIGABRT, `-2`: SIGINT). On Windows, exit codes do not correlate with signals.

### 4.2 Environment Variables (`flutter_tester_device.dart:126-146`)

| Variable | Value / Purpose | Consumer Citation |
|---|---|---|
| `FLUTTER_TEST` | Inherited if set in parent env, else `'true'`. Switches `flutter_test` between `AutomatedTestWidgetsFlutterBinding` (`!= 'false'`) and `LiveTestWidgetsFlutterBinding`. | `flutter_test/lib/src/_binding_io.dart:17-23` |
| `FONTCONFIG_FILE` | Path to generated `<TEMP>/flutter_test_fonts.XXXXXX/fonts.conf`. | `test/font_config_manager.dart:16-30` |
| `SERVER_PORT` | Loopback WebSocket port for `RemoteListener` (omitted in `--experimental-faster-testing`). | `flutter_platform.dart:235-236` |
| `APP_NAME` | Project's `pubspec.yaml` `name` (or `''`). Used to strip `packages/<APP_NAME>/` prefix when mocking assets. | `flutter_test/lib/src/_binding_io.dart:36-37,57-66` |
| `UNIT_TEST_ASSETS` | `<project>/build/unit_test_assets` (if `--test-assets` or native assets present). Registers mock `flutter/assets` handler reading directly from disk. | `flutter_test/lib/src/_binding_io.dart:30-73` |
| `FLUTTER_TEST_IMPELLER` | `'true'` only when `--enable-impeller` is active. | `flutter_tester_device.dart:140-141` |
| `PATH` *(Windows only)* | Prepends native assets Windows build dir when `nativeAssetsBuilder != null`. | `flutter_tester_device.dart:143-145` |

### 4.3 Asset, Font, and Shader Bundle (`build/unit_test_assets/`)

Built by `TestCommand._buildTestAsset` (`commands/test.dart:873-924`), `ManifestAssetBundle` (`asset.dart:222-995`), and `writeBundle` (`bundle_builder.dart:135-248`), with `targetPlatform: TargetPlatform.tester` and `includeAssetsFromDevDependencies: true`:

1. **`AssetManifest.bin`** (`asset.dart:265,956-990`, `flutter/lib/src/services/asset_manifest.dart:14-120`):
   - Encoded with Flutter's `StandardMessageCodec` (`flutter/lib/src/services/message_codecs.dart:260-325`):
     - Type tags: `0` null, `1` true, `2` false, `3` int32, `4` int64, `6` float64 (8-byte aligned), `7` UTF-8 string (expanding length prefix), `12` list, `13` map; host endianness.
     - Expanding length: `0..253` → 1 byte; `254..65535` → `[254, u16]`; `>65535` → `[255, u32]`.
   - Top-level schema: `Map<String, List<Map<String, Object>>>` sorted by entry URI path, where each variant map has `'asset': String` and optional `'dpr': double` (parsed from parent dir matching `/?(\d+(\.\d*)?)x$`).
   - *(Note: `AssetManifest.bin.json` is only emitted for `TargetPlatform.web_javascript`.)*
2. **`FontManifest.json`** (`asset.dart:108,851-866`):
   - JSON array of font family descriptors: `[{"family": "...", "fonts": [{"asset": "...", ...}]}]`.
   - Includes `kMaterialFonts` (`MaterialIcons` → `fonts/MaterialIcons-Regular.otf`) when `uses-material-design: true` (`asset.dart:121-128,858`).
   - Package font families/assets are prefixed with `packages/<package_name>/`.
3. **Material font files & framework shaders** (`asset.dart:626-634,768-849`):
   - `fonts/MaterialIcons-Regular.otf` copied from `bin/cache/artifacts/material_fonts/MaterialIcons-Regular.otf` when `uses-material-design: true`.
   - **Always** includes `shaders/ink_sparkle.frag` and `shaders/stretch_effect.frag` compiled by `impellerc` (`build_system/tools/shader_compiler.dart:166-237`):
     ```sh
     <impellerc> --sksl --runtime-stage-vulkan --iplr \
       --sl=<outputPath> --spirv=<outputPath>.spirv \
       --input=<frag> --input-type=frag \
       --include=<frag_dir> --include=<impellerc_dir>/shader_lib
     ```
     Retries without `--sksl` if SkSL fails (`shader_compiler.dart:253-270`). Deletes `<outputPath>.spirv` afterward.
4. **Other bundle entries:**
   - Regular project + transitive dependency + dev_dependency assets (with resolution variants and optional Dart `AssetTransformer` invocations, `bundle_builder.dart:192-211`).
   - `NOTICES.Z` (zlib-compressed license bundle, `asset.dart:268-274,733-766`).
   - `NativeAssetsManifest.json` copied into `build/unit_test_assets/` if native assets hooks ran (`commands/test.dart:583-592`).
5. **Asset rebuild check (`_needsRebuild`, `commands/test.dart:926-981`):**
   Rebuilds only if `AssetManifest.bin` is missing, `pubspec.yaml` is newer than `AssetManifest.bin`, any asset file is missing or newer, any native-hook dependency is missing or newer, or `build/test_cache/flavor.txt` differs from the current flavor.

### 4.4 FontConfig & Test Fonts

- **Built-in Ahem font:** Passing `--use-test-fonts` invokes `FontCollection::RegisterTestFonts()` (`engine/src/flutter/shell/common/engine.cc:186-188`, `engine/src/flutter/lib/ui/text/font_collection.cc:131-143`), registering the embedded Ahem test font inside the engine binary.
- **Asset fonts disabled by default:** `--disable-asset-fonts` sets `settings.use_asset_fonts = false` (`switches.cc:433-434`), skipping `font_collection_->RegisterFonts(asset_manager_)` (`engine.cc:182-184`) unless explicitly loaded via `dart:ui` / `FontLoader`.
- **Fontconfig isolation (`test/font_config_manager.dart:16-30`):** Writes:
  ```xml
  <fontconfig>
    <dir><FLUTTER_ROOT>/bin/cache/artifacts</dir>
    <cachedir>/var/cache/fontconfig</cachedir>
  </fontconfig>
  ```
  and passes its path via `FONTCONFIG_FILE`. (Only consumed on Linux via `SK_FONTMGR_FONTCONFIG_AVAILABLE`, `engine/src/flutter/txt/src/txt/platform_linux.cc:7,28`.)

### 4.5 Golden Comparator Setup

- **Standard VM tests:** The generated bootstrap sets `goldenFileComparator = LocalFileComparator(Uri.parse('<testUrl>'))` and `autoUpdateGoldenFiles = <updateGoldens>` **before** invoking `flutter_test_config.dart` (`flutter_platform.dart:240-250`).
- **Web / integration-test proxy (`test/test_golden_comparator.dart:40-354`):** Because web/device runtimes cannot run `dart:io`-based `flutter_test_config.dart` comparators directly, `flutter_tools` spawns a headless `flutter_tester --disable-vm-service --non-interactive <listener.dill>` communicating newline-delimited JSON over stdin/stdout (`{"imageFile":..., "key":..., "update":...}` → `{"success":..., "message":...}`).

### 4.6 ICU Data Requirements

- `shell.cc:137-138` calls `fml::icu::InitializeICU(settings.icu_data_path)` (`fml/icu_util.cc:95-105`), which **`FML_CHECK`-aborts** if the file cannot be loaded.
- `tester_main.cc:590-592` sets `settings.icu_data_path = "icudtl.dat"` (relative path!) when `--icu-data-file-path` is not passed.
- A direct Rust orchestrator should **always pass `--icu-data-file-path=<FLUTTER_ROOT>/bin/cache/artifacts/engine/<plat>/icudtl.dat`** explicitly instead of relying on CWD/executable-directory resolution.

---

## 5. Known Differences Across Recent Flutter 3.x Releases and Platforms

| Area | Change / Platform Difference | Evidence |
|---|---|---|
| `frontend_server` snapshot | Migrated from JIT `frontend_server.dart.snapshot` to AOT `frontend_server_aot.dart.snapshot` run via `dartaotruntime` (instead of `dart`). | `artifacts.dart:57,60,721-727`; GitHub `flutter/flutter` migration history |
| Widget creation flag | Compiler flag is `--track-creation-locations` (replacing older Flutter-specific `--track-widget-creation`). | `compile.dart:376,978`; `frontend_server --help` |
| VM Service port flag | `--vm-service-port` replaced legacy `--observatory-port`; `flutter_tester` only accepts `--vm-service-port`. | `flutter_tester --help`; `flutter_tester_device.dart:102` |
| Asset manifest format | `AssetManifest.json` was removed (documented Flutter 3.x breaking change); only `AssetManifest.bin` (and `AssetManifest.bin.json` on web) is generated. | `https://docs.flutter.dev` breaking-change docs; `asset.dart:265-266,680-688` |
| macOS architecture dir | Both `x64` and `arm64` macOS hosts store engine artifacts under `bin/cache/artifacts/engine/darwin-x64/`. | `artifacts.dart:185-190`; verified `arm64` Mach-O on disk |
| Linux architectures | Separate `linux-x64`, `linux-arm64`, and `linux-riscv64` directories; `FONTCONFIG_FILE` actively restricts Skia font fallback. | `base/os.dart:634-636`; `txt/src/txt/platform_linux.cc:7,28` |
| Windows specifics | Executables end in `.exe` (`dart.exe`, `dartaotruntime.exe`, `flutter_tester.exe`, `impellerc.exe`); `PATH` must prepend native-assets build dir; exit codes do not map to POSIX signals; `impellerc` can fail on non-ASCII paths or AppLocker/Application Control (`1260`/`4551`). | `artifacts.dart:109-111`; `flutter_tester_device.dart:143-145,238-241`; `shader_compiler.dart:331-371` |
| Dart SDK version & `frontend_server` path | Older Flutter 3.x used `frontend_server.dart.snapshot` or engine-dir snapshots; Flutter 3.50.4 uses `bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot`. | `artifacts.dart:721-727` |

---

## 6. Hard Blockers and Subtle Invariants for a Direct Rust Orchestrator

**Direct `flutter_tester` invocability verdict: NO hard blocker.** In Flutter 3.50.4, `flutter_tester` can be spawned directly from Rust with zero `flutter_tools` involvement. However, a Rust orchestrator **must** honor the following invariants:

1. **Always pass `--icu-data-file-path` explicitly.** If omitted, `tester_main.cc:590-592` defaults to literal `"icudtl.dat"` and `fml::icu::InitializeICU` aborts with `FML_CHECK` if not found (`fml/icu_util.cc:97-98`).
2. **Engine defaults baked into `tester_main.cc`:**
   - Hardcoded viewport: `2400×1800` physical pixels at DPR `3.0` (`800×600` logical), 60 Hz, display ID 0, view ID 0 (`tester_main.cc:82-102`).
   - Hardcoded test locales: `en_US` and `zh_CN` via synthetic `flutter/localization` platform message (`tester_main.cc:368-377`).
   - Single-threaded by default: platform, raster, UI, and IO task runners all share the main thread unless `--force-multithreading` is passed (`tester_main.cc:321-324`).
   - Auto-termination: `ScriptCompletionTaskObserver` stops the message loop once `!EngineHasLivePorts() && !EngineHasPendingMicrotasks()` unless `--run-forever` is passed (`tester_main.cc:219-256`).
   - Unhandled exceptions call `::exit(1)` (`tester_main.cc:616-622`).
   - `settings.leak_vm = false` and `settings.enable_platform_isolates = true` (`tester_main.cc:586-587`).
3. **Unlisted flags passed by `flutter_tools`:** `--non-interactive`, `--verify-entry-points`, and `--packages=...` are absent from `switch_defs.h` and `flutter_tester --help`, yet `flutter_tools` still passes them (`flutter_tester_device.dart:111,117,120`). Because `flutter_tester` runs a precompiled `.dill`, it does not need `--packages` for compilation.
4. **Two distinct `frontend_server_aot.dart.snapshot` files exist:** Always resolve `<FLUTTER_ROOT>/bin/cache/dart-sdk/bin/snapshots/frontend_server_aot.dart.snapshot` (`artifacts.dart:721-727`), matching `flutter_tools` — do not blindly assume the engine-dir copy is byte-identical.
5. **No `--help` / hidden flags in `frontend_server`:** Feature-probe or version-gate against Flutter SDK version metadata (`bin/cache/flutter.version.json`) rather than parsing `frontend_server --help`.
6. **Strict compiler serialization & state hygiene:**
   - `frontend_server` handles **one** `compile`/`recompile` request at a time.
   - Always send `accept` + `reset` after copying `output.dill` to a per-test path (otherwise subsequent tests retain the previous test's `main()` library in the kernel output).
   - On compile error (`errorCount > 0`), kill and respawn `frontend_server` rather than reusing it (`test_compiler.dart:300-307`).
   - Always pass `--no-print-incremental-dependencies` if you don't need `+`/`-` source diffs.
   - Pass `--enable-experiment=alternative-invalidation-strategy` to match `flutter_tools`'s incremental invalidation semantics (`compile.dart:583`).
7. **Decode compiler stderr and tester stdout/stderr permissively:** Both can contain invalid UTF-8 bytes (`compile.dart:419,1007`, `runner.dart:779`).
8. **`flutter_test_config.dart` must NOT be chained:** Stop at the first discovered config file or at the directory containing `pubspec.yaml` (`test/test_config.dart:17-37`).
9. **Emit matching `// @dart=M.m` header and `const packageConfigLocation`:** Match the test file's effective language version (with `dart/language_version.dart` fallback order) and keep `const packageConfigLocation = '<file:// URI>';` for DevTools compatibility (`flutter_platform.dart:183-190,842-855`).
10. **Asset bundle quirks:**
    - `AssetManifest.bin` uses Flutter's `StandardMessageCodec` (host endianness, 8-byte alignment for `float64` DPR values!).
    - Include `shaders/ink_sparkle.frag` and `shaders/stretch_effect.frag` compiled via `impellerc` (`--sksl --runtime-stage-vulkan --iplr`), or widgets using ink sparkle / overscroll stretch fail at runtime when loading shaders.
    - Set `UNIT_TEST_ASSETS` **and** `APP_NAME` together — `mockFlutterAssets()` has `assert(Platform.environment['APP_NAME'] != null)` (`flutter_test/lib/src/_binding_io.dart:36`).
    - Set `FLUTTER_TEST=true` (unless explicitly overridden by the caller) so `flutter_test` selects `AutomatedTestWidgetsFlutterBinding`.
11. **Dart plugin registrant gap in `flutter_tools`:** `TestCompiler` writes `.dart_tool/flutter_build/dart_plugin_registrant.dart` and puts it in `invalidatedRegistrantFiles`, but omits the `dartPluginRegistrant:` named parameter when calling `compiler!.recompile(...)` (`test_compiler.dart:283-291` vs `compile.dart:834-836`). A Rust orchestrator should decide explicitly whether to pass `--source` + `-Dflutter.dart_plugin_registrant=` when Dart plugins exist (and fall back if needed).
12. **Kill `flutter_tester` cleanly on Windows vs POSIX:** Expect `-9` (`SIGKILL`) on Unix after WebSocket teardown; on Windows do not treat process exit code from termination as a signal error.
13. **Fallback triggers:** Web (`--platform chrome`), integration tests (`integration_test/`), coverage (`--coverage`, `--merge-coverage`, `--branch-coverage`), and debugger modes (`--start-paused`, `--enable-vmservice`) require extra protocols (DDS, VM Service coverage collection, Chrome/device tooling) and should transparently fall back to `flutter test --no-pub` in v1.
