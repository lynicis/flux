# Multi-Suite Test Bundling and Isolate Reuse Trade-offs

Research artifact for Wayfinder ticket [`audit-test-bundling-and-isolate-reuse`](../tickets/audit-test-bundling-and-isolate-reuse.md).
Reference local SDK: **Flutter 3.50.4 / Dart 3.14.4** at `/opt/homebrew/share/flutter` (engine revision `9cd60c2018612c4602571f959abc20236181c996`, framework revision `fd84ba6db81a704a5cc59ea539c3ecc244c930b3`).
Cached test packages inspected: `test-1.32.0`, `test_api-0.7.14`, `test_core-0.6.20` under `~/.pub-cache/hosted/pub.dev/`.

---

## Executive Summary

| Strategy | Compilation Cost | Engine / Process Cost | Isolation Boundary | Compatibility Risk |
|---|---|---|---|---|
| **One OS process per suite + resident `frontend_server` (`flutter test` default)** | 1× cold compile + N× incremental `recompile`→`accept`→`reset` (serialized queue) | N× `flutter_tester` OS process spawns (concurrent up to `-j`) | Full OS process + VM + isolate | Baseline (100% parity) |
| **Synthetic single-entrypoint bundle (1 isolate, N suites; e.g., `very_good_cli`)** | 1× compile of combined entrypoint | 1× `flutter_tester` OS process, 1× isolate | None (shared heap, globals, bindings, mocks, `HttpOverrides`, golden comparator) | **High** — breaks real-world widget tests unless guarded/opted out |
| **Lightweight engine / multi-isolate in 1 `flutter_tester` (Flutter `--experimental-faster-testing`)** | 2× compiles (`child_test_isolate_spawner.dill` + `root_test_isolate_spawner.dill`) | 1× `flutter_tester` OS process, N× isolates via internal FFI `Spawn` | Separate Dart isolate per suite (shared OS process, CWD, env, native libs, shared VM) | **Medium–High** — relies on internal engine C symbols, custom merged `package_config.json`, disables `-j`/VM service/IPv6; documented bugs |
| **Multi-isolate pool via `Isolate.spawnUri` in warm `flutter_tester` (`--run-forever`)** | Per-suite `.dill` via `frontend_server` (or pre-warmed incremental cache) | K× warm `flutter_tester` OS processes (K = worker count), N× fresh isolates | Separate Dart isolate per suite (shared OS process, CWD, env, native libs) | **Medium** — needs custom coordinator, clean isolate teardown to avoid leaked ports/memory, still shares OS process state |

**Core architectural takeaway:** Avoid synthetic single-isolate bundling as the default execution mode. It destroys semantic parity across real Flutter widget tests in ways that cannot be reliably papered over (shared `TestWidgetsFlutterBinding` singleton, non-reset `TestDefaultBinaryMessenger` mock handlers, `flutter_test`’s own global `_isTearDownForTestFileConfigured` flag, `HttpOverrides.global`, `goldenFileComparator`, and user static state). By contrast, **separate-isolate-per-suite** (either one `flutter_tester` process per suite with warm `frontend_server` incremental kernel compilation, or spawning fresh isolates per suite inside a bounded pool of `flutter_tester` processes) preserves Dart-level isolation while attacking the dominant compilation overhead.

---

## 1. Synthetic Single-Entrypoint Test Bundling

### 1.1 How `very_good_cli` bundles tests

In `VeryGoodOpenSource/very_good_cli`, `very_good test` defaults to `--optimization`, driven by its Mason template under `bricks/test_optimizer`, which generates a temporary synthetic entrypoint (traditionally `test/.test_optimizer.dart`) that imports multiple `*_test.dart` files and runs them together in a single test runner invocation/isolate.

Observed design mechanisms and workarounds from `VeryGoodOpenSource/very_good_cli` docs and issues:
- **Opt-out mechanisms:** `--no-optimization`, `--exclude-optimization=<glob>`, and the per-file `skip_very_good_optimization` tag exist specifically because bundling breaks incompatible suites (`https://cli.vgv.dev/docs/commands/test`). `--update-goldens` automatically disables optimization, and `--platform` historically disabled it as well.
- **Golden file workaround (`_TestOptimizationAwareGoldenFileComparator`):** Because all tests share one entrypoint and one global `goldenFileComparator`, `very_good_cli` replaces `goldenFileComparator` with a custom wrapper that searches under `test/` by path suffix. Per `VeryGoodOpenSource/very_good_cli#1829`, this breaks:
  1. Custom comparators (e.g., `alchemist`’s `PlatformGoldensConfig`) that expect or wrap a strict `LocalFileComparator`.
  2. Duplicate golden filenames across subdirectories (e.g., `test/blue/box.png` and `test/red/box.png`), causing `Bad state: Too many elements` errors.
  3. Brand-new/missing golden files, throwing `No element` instead of standard `LocalFileComparator` missing-file errors.
- **State leakage & scaffolding mismatches:** Per `VeryGoodOpenSource/very_good_cli#773` and `#772`, tests that pass under `flutter test` can fail under `very_good test` due to top-level/shared mutable state, inter-test ordering, and `setUpAll` scoping across combined files.
- **Monorepo / CI file collisions:** Because the generated `.test_optimizer.dart` lives inside `test/`, concurrent runs (e.g., with Melos in CI) can encounter race conditions or cache inconsistencies (`VeryGoodOpenSource/very_good_cli#947`).

*(Note: The `very_good_cli` details above come from public documentation and GitHub issue summaries surfaced during web search, not a local checkout of `very_good_cli`.)*

### 1.2 How Flutter’s `--experimental-faster-testing` works (Flutter 3.50.4)

Flutter’s own faster-testing flag is **not** single-isolate bundling. It is a **single-process, multi-isolate** launcher implemented directly in `flutter_tools`:

- Flag declaration (hidden unless `--verbose` help): `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/commands/test.dart:99-103`.
- Dispatch & restrictions: `commands/test.dart:516-531, 612-618, 643-660, 733-761`:
  - Ignored for integration tests, web tests, and single-file runs (`_testFileUris.length == 1`).
  - Explicitly incompatible with `-j/--concurrency`, `--enable-vmservice`, and `--ipv6` (all ignored with status messages).
- Implementation: `FlutterTestRunner.runTestsBySpawningLightweightEngines` in `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/runner.dart:607-789`:
  1. **Merged `package_config.json`** (`runner.dart:214-265`): Writes `build/isolate_spawning_tester/.dart_tool/package_config.json` combining the project’s packages with `flutter_tools`’s own `package:ffi` and `package:test_core`.
  2. **Two generated Dart files compiled to `.dill`** (`runner.dart:667-735`):
     - `child_test_isolate_spawner.dart` (`runner.dart:267-408`): Imports **every** `*_test.dart` file (and its discovered `flutter_test_config.dart`), embeds `packageTestArgs` and `testPaths`, and switches on `PlatformDispatcher.instance.defaultRouteName` in `testMain()` to call `createChannelAndConnect()` — which sets `goldenFileComparator = LocalFileComparator(Uri.parse(path))`, `autoUpdateGoldenFiles`, connects an `IsolateChannel` via `IsolateNameServer.lookupPortByName(name)!`, and starts `RemoteListener`.
     - `root_test_isolate_spawner.dart` (`runner.dart:410-553`): Runs in the root isolate, loads `child_test_isolate_spawner.dill` via FFI `LoadLibraryFromKernel`, spawns a command isolate, registers a custom `SpawnPlugin extends PlatformPlugin`, and invokes `test_core/src/executable.dart`’s `main()` directly inside `flutter_tester` (bypassing the host WebSocket harness server entirely).
  3. **Internal engine FFI symbols** (`runner.dart:340-350, 430-434`):
     - `@Native<Void Function(Pointer<Utf8>, Pointer<Utf8>)>(symbol: 'Spawn')`
     - `@Native<Handle Function(Pointer<Utf8>)>(symbol: 'LoadLibraryFromKernel')`
     - `@Native<Handle Function(Pointer<Utf8>, Pointer<Utf8>)>(symbol: 'LookupEntryPoint')`
     - Confirmed exported in the local macOS Flutter 3.50.4 `flutter_tester` binary (`/opt/homebrew/share/flutter/bin/cache/artifacts/engine/darwin-x64/flutter_tester`) via `nm -gU`: `_LoadLibraryFromKernel`, `_LookupEntryPoint`, `_Spawn`.
  4. **Single `flutter_tester` invocation** (`runner.dart:737-788`): Launches one `flutter_tester` process with `--disable-vm-service` and `root_test_isolate_spawner.dill`. Each test suite runs in its **own Dart isolate** with its own `PlatformDispatcher.defaultRouteName` set to the sanitized test path.

**Known defects in `--experimental-faster-testing`:**
- Directly visible in Flutter 3.50.4 source (`runner.dart:318-321`): `Uri.file(testConfigFile.path, windows: true)` is hardcoded for `flutter_test_config.dart` imports on **all** platforms (POSIX bug).
- Also directly visible in `runner.dart:294-296, 360`: `pathToImport` replaces every non-alphanumeric character with `_` (possible collisions between `foo_bar_test.dart` and `foo-bar_test.dart`), and `goldenFileComparator = LocalFileComparator(Uri.parse(path))` passes a raw path rather than a `file:` URI (`Uri.file(...)`).
- Also directly visible in `runner.dart:716-749`: `buildInfo` is updated to point to the merged `package_config.json`, while line 748 still passes `--packages=${debuggingOptions.buildInfo.packageConfigPath}` (the original unmerged config) to `flutter_tester`.
- Also directly visible in `runner.dart:775`: `FontConfigManager().fontConfigFile.path` is instantiated inline and never `.dispose()`d.
- Documented GitHub issues in `flutter/flutter`:
  - `flutter/flutter#146603`: Early shutdown blockers where spawned lightweight engines stayed alive due to open `ReceivePort`s.
  - `flutter/flutter#160685`: Integration test timeouts exercising `--experimental-faster-testing` after Dart SDK rolls.
  - `flutter/flutter#168268`: Mixed real-world performance results depending on widget-test mix and concurrency.
  - `flutter/flutter#190784`: Failure to resolve the project’s own `package:` URIs under `--experimental-faster-testing`.

**Trade-off summary vs. single-isolate bundling:**
- Flutter’s `--experimental-faster-testing` **preserves Dart isolate boundaries** per suite (avoiding the worst global-state, binding-singleton, and mock-handler leaks), while paying only one OS process startup and loading a single shared kernel library.
- However, it is explicitly **experimental**, relies on undocumented internal C symbols in `flutter_tester` (`Spawn`, `LoadLibraryFromKernel`, `LookupEntryPoint`), compiles all selected suites together upfront (hurting single-file incremental latency), and still shares OS-level process state.

---

## 2. `frontend_server`: `--initialize-from-dill`, Incremental Recompilation, and Resident Compilation

### 2.1 How `flutter_tools` drives `frontend_server` in standard `flutter test`

`TestCompiler` (`/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/test_compiler.dart`) wraps a single `ResidentCompiler` (`DefaultResidentCompiler` in `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/compile.dart`).

**Process launch (`compile.dart:946-1002`):**
Runs `dartaotruntime <frontend_server_aot.dart.snapshot>` with:
- `--sdk-root <flutter_patched_sdk>`
- `--incremental`
- `--no-print-incremental-dependencies` (when `testCompilation: true`, `compile.dart:969`)
- `--target=flutter`
- `--experimental-emit-debug-metadata` (`compile.dart:974`)
- `--output-dill <temp_dir>/output.dill` (`test_compiler.dart:131`, `compile.dart:976`)
- `--packages <package_config.json>` (`compile.dart:982`)
- `--track-creation-locations` (when `trackWidgetCreation` is enabled, `compile.dart:984`)
- `--initialize-from-dill <build/test_cache/...cache.dill.track.dill>` (`test_compiler.dart:123, 145-163`, `compile.dart:989`)
- `--assume-initialize-from-dill-up-to-date` (optional, `compile.dart:990`; **not** set by default in `TestCompiler`)
- `--verbosity=error` (`compile.dart:1000`)

**Serialized compilation loop (`test_compiler.dart:239-338`):**
1. Requests enter `compilationQueue` and execute **strictly one at a time** (`test_compiler.dart:240-249`).
2. **Plugin registrant caching** (`test_compiler.dart:260-281`): Tracks `_registrantLanguageVersion`. It only regenerates `dart_plugin_registrant.dart` and adds it to `invalidatedFiles` when the entrypoint’s language version changes from the previous compile.
3. **First request** (`compile.dart:876-885, 1029-1035`): Sends `compile <mainUri>` on stdin. `frontend_server` initializes its incremental component from `--initialize-from-dill` (if present), invalidates changed sources, compiles the test listener, and writes `output.dill`.
4. **Subsequent requests** (`compile.dart:886-916`): Sends:
   ```text
   recompile <mainUri> <uuid>
   <invalidatedUri1>
   ...
   <uuid>
   ```
   `TestCompiler` passes `<Uri>[request.mainUri, ...invalidatedRegistrantFiles]` as the invalidated set (`test_compiler.dart:283-291`).
5. **Output snapshotting & cache growth** (`test_compiler.dart:307-325`): Because `frontend_server` overwrites the single `output.dill` on every compile, `TestCompiler` copies it to `<listener.dart>.dill` so each `flutter_tester` subprocess gets an immutable file. If the new `output.dill` is **larger** than the on-disk `test_cache/...cache.dill` (or on `firstCompile` / missing cache), it copies `output.dill` to `testFilePath` so future runs start with a richer superset of compiled package libraries.
6. **Commit & reset** (`test_compiler.dart:331-332`, `compile.dart:1177-1212`):
   - `compiler!.accept()` writes `accept\n` to stdin, confirming the compilation as the new baseline.
   - `compiler!.reset()` writes `reset\n` to stdin, clearing the compiler’s pending delta/invalidation state so the next `recompile` starts cleanly from the accepted kernel rather than accumulating stale overrides.
   - On compilation error (`outputPath == null || errorCount > 0`), `TestCompiler` **shuts down and kills** the resident `frontend_server` (`test_compiler.dart:298-306`) rather than risking corrupt state (it does not call `reject()` here; `reject()` in `compile.dart:1185-1205` is used for hot-reload rollback in `flutter run`).

### 2.2 Implications for a Rust `flux test` driver

- **`--initialize-from-dill` + resident `frontend_server`** gives fast incremental compilation **without** sacrificing per-suite isolation: libraries shared across tests (Flutter framework, Material/Cupertino, app packages) stay compiled in memory and in the cached `.dill`.
- **Important serialization constraint:** A single `frontend_server` process is strictly sequential (`test_compiler.dart:97-99, 240-249`). For a cold run over many suites, either:
  - Keep a small pool of `frontend_server` workers (wait — each duplicates memory), OR
  - Warm the shared `test_cache` `.dill` (or pass `--initialize-from-dill` to N workers once built), OR
  - Reuse the accepted delta semantics with `accept` + `reset` on a single resident server when `recompile` is already fast (tens of ms per suite once dependencies are warm).
- **Important subtlety on `reset` vs `accept`:** Because `TestCompiler` calls `accept()` *before* `reset()`, every newly compiled test file’s libraries remain inside `frontend_server`’s in-memory kernel state across the run. Notice the **listener URI** trap: `flutter_platform.dart:824-833` creates a new temp directory `flutter_test_listener.<rand>/listener.dart` for every suite, so `accept()` retains previous listener libraries unless they are overwritten or re-used. Reusing a bounded set of listener paths or compiling the test file directly (or keeping the synthetic listener minimal) avoids unbounded kernel growth.
- **No `--assume-initialize-from-dill-up-to-date` without invalidation:** Without exact file-mtime/hash tracking (especially for `package_config.json`, SDK revision, dart defines, and changed Dart files), passing `--assume-initialize-from-dill-up-to-date` risks stale bytecode.

---

## 3. Process Reuse vs. Multi-Isolate vs. One OS Process per Suite

### 3.1 What `flutter_tester` supports in Flutter 3.50.4

Inspected directly via `/opt/homebrew/share/flutter/bin/cache/artifacts/engine/darwin-x64/flutter_tester --help`:

- **Default mode** (used by `FlutterTesterTestDevice` in `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/flutter_tester_device.dart:88-123`):
  - Flags: `--disable-vm-service` (unless coverage/`--start-paused`/`--enable-vmservice`), `--enable-checked-mode`, `--verify-entry-points`, `--enable-software-rendering`, `--skia-deterministic-rendering`, `--non-interactive`, `--use-test-fonts`, `--disable-asset-fonts`, `--packages=<package_config.json>`, `--flutter-assets-dir=<dir>`, `<entrypoint.dill>`.
  - Environment (`flutter_tester_device.dart:131-145`): `FLUTTER_TEST`, `FONTCONFIG_FILE`, `SERVER_PORT`, `APP_NAME`, `UNIT_TEST_ASSETS`, optional `FLUTTER_TEST_IMPELLER`, Windows `PATH` for native assets.
  - Exits automatically when the root isolate finishes; `flutter_tools` kills it with `SIGKILL` (`flutter_tester_device.dart:231-233`) once the WebSocket channel closes.
  - Note: By default, `flutter_tester` runs platform, UI, GPU, and IO task runners on a **single thread** (`--force-multithreading` opts into separate threads).
- **`--run-forever`**: Keeps the shell running after the Dart script has completed in `--non-interactive` mode. Useful for hosting a long-lived worker isolate that spawns child test isolates on demand.
- **`--leak-vm`**: By default, `flutter_tester` leaks the shared Dart VM when the last shell shuts down (`--leak-vm=true`); pass `--leak-vm=false` to tear it down cleanly.
- **`--route`**: Starts the app with a specific `PlatformDispatcher.defaultRouteName`.
- **Internal FFI symbols exported by `flutter_tester`**: `_LoadLibraryFromKernel`, `_LookupEntryPoint`, `_Spawn` (used by `--experimental-faster-testing` to spawn secondary lightweight Flutter engines sharing the same Dart VM group/process).

### 3.2 Comparing the three execution models

1. **One `flutter_tester` OS process per suite (default `flutter test` model)**
   - **Pros:** Total isolation (heap, static fields, singletons, `HttpOverrides.global`, `IOOverrides`, `Directory.current`, `Platform.script`, env vars, native FFI library state, memory reclaimed completely by OS on exit). Supports `-j/--concurrency`, VM service, coverage, and exact parity with `flutter test`.
   - **Cons:** Pays `fork`/`exec` + Dart VM + ICU/Skia/fontconfig initialization cost N times (mitigated across CPU cores by `-j`, still real CPU/wall cost when N is 67+ or hundreds of suites).

2. **Warm `flutter_tester` worker pool spawning fresh isolates via `Isolate.spawnUri`**
   - This is the exact model `package:test_core` uses on the standalone Dart VM (`/Users/lynicis/.pub-cache/hosted/pub.dev/test_core-0.6.20/lib/src/runner/vm/platform.dart:381-443`): it runs `Isolate.spawnUri(dillUri, [], sendPort, packageConfig: ..., checked: true)` to give each test suite its own fresh isolate inside the host VM.
   - **Pros:** Eliminates N−K OS process startups while keeping **per-suite Dart isolate isolation** (fresh globals, fresh `TestWidgetsFlutterBinding._instance`, fresh `TestDefaultBinaryMessenger`, fresh `goldenFileComparator`, fresh `HttpOverrides.global`, fresh `Zone.root`). Also allows compiling suites individually and incrementally.
   - **Caveats / unknowns to validate in prototype:**
     - **Flutter engine binding availability inside `Isolate.spawnUri`:** A spawned Dart isolate via `Isolate.spawnUri` is a **pure Dart isolate**, NOT a Flutter root/secondary UI isolate attached to a `PlatformDispatcher` / `Engine` shell! Flutter widget tests require `dart:ui` engine bindings (`PlatformDispatcher`, `SceneBuilder`, `Canvas`, `instantiateImageCodec`, Ahem font resolution, `flutter/assets` platform channel). That is **why** Flutter’s `--experimental-faster-testing` uses the engine-specific C symbol `Spawn` (`runner.dart:340`) instead of `Isolate.spawnUri`!
     - **Native/OS-level state is still shared** across isolates inside one `flutter_tester` process: `Directory.current`, process environment variables, loaded dynamic libraries / FFI C globals, signal handlers, file descriptors, and OS-level memory fragmentation / RSS high-water mark.
     - **Memory & hanging ports:** As seen in `flutter/flutter#146603`, unclosed `ReceivePort`s or leaked native resources (`ui.Image`, Skia caches, `FontConfig`) accumulate inside a long-lived `flutter_tester` process unless capped/recycled (e.g., max suites per worker or RSS cap).

3. **Warm `flutter_tester` worker pool spawning secondary engines via `Spawn` (internal symbol)**
   - **Pros:** Unlike `Isolate.spawnUri`, each spawned isolate IS a real Flutter engine shell with its own `dart:ui` / `PlatformDispatcher` / rendering context AND its own Dart isolate heap.
   - **Cons:** `Spawn`, `LoadLibraryFromKernel`, and `LookupEntryPoint` are **undocumented, internal `flutter_tester` C symbols**, not a public versioned ABI. They could change signature or be removed across Flutter releases — violating stability across modern stable Flutter versions unless gated by runtime probing + fallback to one-process-per-suite. Also shares OS-level process state and risks the same `flutter/flutter#146603` shutdown/leak issues.

4. **Single isolate running multiple suites sequentially (synthetic bundle)**
   - **Pros:** Fastest naive startup (1 process, 1 isolate, 1 compile).
   - **Cons:** Catastrophic compatibility surface (detailed in Section 4). Every real Flutter widget test repo eventually hits silent cross-suite contamination or hard crashes.

*(Note: `dart-lang/test#1567` documents the long-standing Dart ecosystem tension: running tests in separate isolates has measurable startup overhead, yet `package:test` deliberately refuses single-isolate bundling by default because global/static state leaks produce flaky, order-dependent failures.)*

---

## 4. Concrete Failure Modes in Real Flutter Widget Tests

Below are the 10 failure categories with exact primary-source evidence showing **which mode breaks** (`Single-Isolate Bundle` vs. `Multi-Isolate in 1 Process` vs. `1 Process per Suite`).

### 4.1 Global / Static Mutable State (User Code & `flutter_test` Internals)
- **Failure:** Top-level variables, singletons (`GetIt`, DI containers, Riverpod/BLoC caches, lazy `late final`s), and static fields persist across suites in the same isolate. In `testWidgets`, `late final` initialized once in suite A throws `LateInitializationError: Field has already been initialized` in suite B.
- **Hidden `flutter_test` internal global:** `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/test_compat.dart:277-298` defines a library-global boolean:
  ```dart
  bool _isTearDownForTestFileConfigured = false;
  ```
  When `LeakTesting.enabled` is true, `_maybeConfigureTearDownForTestFile()` registers `tearDownAll(_tearDownForTestFile)` **only on the first `_declarer`**, silently skipping file-level leak-tracking teardown for every subsequent bundled suite (or attaching it to the wrong group).
- **Single-isolate:** **Breaks.** | **Multi-isolate (1 process):** Isolated (Dart heap per isolate); only C/FFI globals leak. | **1 process/suite:** Isolated.

### 4.2 `TestWidgetsFlutterBinding` Singleton State
- **Failure:** Both `TestWidgetsFlutterBinding._instance` (`/opt/homebrew/share/flutter/packages/flutter_test/lib/src/binding.dart:1249`), `AutomatedTestWidgetsFlutterBinding._instance` (`binding.dart:2310`), and `TestDefaultBinaryMessengerBinding._instance` (`binding.dart:116`) are permanent process-isolate singletons.
  - `TestWidgetsFlutterBinding.ensureInitialized()` (`binding.dart:1279-1283`) returns `_instance` if already created — so if suite A initializes a custom `TestWidgetsFlutterBinding` subclass (e.g., to override `overrideHttpClient` or `registerTestTextInput`), suite B silently inherits suite A’s binding instead of its own.
  - `binding.reset()` (`binding.dart:1136-1147`) only resets `_restorationManager`, `defaultRouteNameTestValue`, gesture binding, `testTextInput`, `CustomSemanticsAction`, and focus manager lifecycle awareness.
  - `postTest()` (`binding.dart:2195-2277`) restores `FlutterError.onError`, `FlutterError.demangleStackTrace`, `FocusManager`, key states, mouse tracker, `ServicesBinding.resetInternalState()` (`scheduler/binding.dart:403-406` resets `_lifecycleState`/`_framesEnabled`; `widgets/binding.dart:553-560` disposes inspector notifiers), and `platformDispatcher.resetInternalState()` (`window.dart:711-713`).
  - **What is NOT reset** by `reset()`/`postTest()` between tests in the same isolate: custom `TestWidgetsFlutterBinding` subclass, `imageCache` contents (unless evicted), `defaultTestTimeout`, `platformDispatcher.views` / `TestFlutterView` overrides if not cleared by user `addTearDown`, and `overrideHttpClient`.
  - Suite A calling `TestWidgetsFlutterBinding.ensureInitialized()` inside `main()` with `AutomatedTestWidgetsFlutterBinding` cannot coexist with Suite B calling `MyCustomBinding.ensureInitialized()` (assertion/type failure or silently ignored binding).
- **Single-isolate:** **Breaks.** | **Multi-isolate (1 process):** Isolated. | **1 process/suite:** Isolated.

### 4.3 `setUpAll` / `tearDownAll` Ordering, Scoping & Duplicate Names
- **Failure:** In `test_api` (`/Users/lynicis/.pub-cache/hosted/pub.dev/test_api-0.7.14/lib/src/backend/declarer.dart:64-89, 346-370, 438-485`), `setUpAll` and `tearDownAll` are appended to the enclosing `Group` / `Declarer`.
  - If a naive bundler calls `suiteA.main(); suiteB.main();` at the top level of one `main()`, **all** `setUpAll`s from both suites execute before *any* test runs (or in merged order), cross-contaminating global mocks/state, and if suite A’s `setUpAll` fails, suite B’s tests may be skipped or run against broken state.
  - Top-level test/group names that match across two bundled files throw `DuplicateTestNameException` (`declarer.dart:484-485`) unless each suite is wrapped in a unique `group(path, ...)`.
  - Even when wrapped in per-file `group(path, ...)`, wrapping changes `test` full names (breaking `--name` / `--plain-name` regex filters and IDE/JSON reporter parity) and wraps `main()` synchronously — which fails when a test file has an `async` `main()` (`Future<void> main() async { await loadFixture(); testWidgets(...); }`), because `group()` expects a synchronous body (`void Function()`).
  - Running `flutter_test`’s direct `_declarer` fallback (`test_compat.dart:28-49`) also relies on `Zone.current[#test.declarer]`.
- **Single-isolate:** **Breaks** (especially for `async main()`, name filtering, and `setUpAll` isolation). | **Multi-isolate (1 process):** Isolated. | **1 process/suite:** Isolated.

### 4.4 Nested `flutter_test_config.dart` Files
- **Discovery rule:** `findTestConfigFile()` (`/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/test_config.dart:17-37`) walks **upward** from `testFile.parent`, returning the **nearest** `flutter_test_config.dart` and stopping at `pubspec.yaml`.
- **Standard behavior:** `flutter_platform.dart:183-186, 251-255` imports that single config file and invokes `() => test_config.testExecutable(_testMain)`.
- **Failure modes in bundling:**
  1. Different subdirectories can have **different** `flutter_test_config.dart` files (e.g., `test/golden/flutter_test_config.dart` vs. `test/widget/flutter_test_config.dart` vs. none at `test/`). A single global wrapper applies the wrong config or skips nested configs.
  2. Even if each suite is wrapped individually in its own `testExecutable(...)` call inside one isolate, `testExecutable` callbacks commonly set `goldenFileComparator`, `HttpOverrides.global`, `Bloc.observer`, `GoogleFonts.config`, `loadAppFonts()`, or `TestWidgetsFlutterBinding.ensureInitialized()` assuming they own the entire isolate lifetime and **never** undo those mutations after `await testMain()` returns.
  3. In a single isolate, `test_config.dart` can also execute `testExecutable()` around registration vs. execution differently from standard `flutter test` (where `testMain()` runs inside `RemoteListener.start()`).
- **Single-isolate:** **Breaks** when configs differ or mutate globals. | **Multi-isolate (1 process):** Isolated (each isolate runs its own `testExecutable` — note Flutter’s own `--experimental-faster-testing` still has the `windows: true` URI bug at `runner.dart:320`). | **1 process/suite:** Isolated.

### 4.5 Relative Golden File Paths (`goldenFileComparator`)
- **Mechanics:**
  - `goldenFileComparator` is a **top-level mutable global** in `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/goldens.dart:194` (defaulting to `TrivialComparator._()`).
  - Standard `flutter test` bootstrap sets `goldenFileComparator = LocalFileComparator(Uri.parse('$testUrl'));` and `autoUpdateGoldenFiles = $updateGoldens;` per suite (`flutter_platform.dart:241-244`).
  - `LocalFileComparator` (`/opt/homebrew/share/flutter/packages/flutter_test/lib/src/_goldens_io.dart:68-87, 130-131`) captures `final Uri basedir = _getBasedir(testFile, pathStyle)` at construction time and resolves every relative golden key against `basedir`.
- **Failure modes in bundling:**
  1. Calling `matchesGoldenFile('button.png')` from `test/a/a_test.dart` and `test/b/b_test.dart` resolves relative to **whichever `LocalFileComparator` is currently assigned to the global variable** at test *execution* time — not declaration time.
  2. Attempting to swap `goldenFileComparator` inside `setUpAll` / `tearDownAll` breaks if:
     - tests run interleaved/randomized (`--test-randomize-ordering-seed`),
     - a test or `flutter_test_config.dart` wraps `goldenFileComparator` (like `alchemist` or a tolerant comparator) and expects it not to be clobbered,
     - or a suite’s `goldenFileComparator` changes and isn’t restored (`_verifyAutoUpdateGoldensUnset` at `binding.dart:2091-2104` only checks `autoUpdateGoldenFiles`, **not** `goldenFileComparator`).
  3. Heuristic suffix-search comparators (`very_good_cli#1829`) break on duplicate filenames, new/missing goldens, and custom `LocalFileComparator` subclasses.
- **Single-isolate:** **Breaks.** | **Multi-isolate (1 process):** Isolated (each isolate has its own global `goldenFileComparator`). | **1 process/suite:** Isolated.

### 4.6 `Directory.current` and `Platform.script`
- **`Directory.current`:** `flutter_tester_device.dart` does not override the working directory; tests inherit the project root. Any test calling `Directory.current = tempDir` without restoring it mutates **OS process-wide state** — affecting concurrent and subsequent suites in **both** single-isolate bundles **and** multi-isolate single-process runners!
- **`Platform.script`:** In standard `flutter test`, `Platform.script` is already the generated listener `.dill` URI (not the `*_test.dart` path). In a bundled single-entrypoint `.dill`, all suites share the bundle’s `Platform.script` URI (which may also live in a different directory than `test/`). Note that `flutter_test` itself never uses `Platform.script` for goldens; it passes `$testUrl` directly (`flutter_platform.dart:242`).
- **Single-isolate:** **Breaks** on `Directory.current` mutations (and changes `Platform.script`). | **Multi-isolate (1 process):** **`Directory.current` still breaks** (OS process global!). | **1 process/suite:** Isolated.

### 4.7 `HttpOverrides` / `IOOverrides`
- **Mechanics:** `TestWidgetsFlutterBinding.initInstances()` (`binding.dart:1296-1298`) calls `binding.setupHttpOverrides()`, which unconditionally assigns:
  ```dart
  HttpOverrides.global = _MockHttpOverrides();
  ```
  (`/opt/homebrew/share/flutter/packages/flutter_test/lib/src/_binding_io.dart:26-28`).
- **Failure modes:**
  - `HttpOverrides.global` and `IOOverrides.global` are **isolate-global static fields** in `dart:io` and are **never checked or restored** by `TestWidgetsFlutterBinding.postTest()` (`binding.dart:2195-2277`).
  - Real widget tests commonly set `HttpOverrides.global = null;` (to hit a loopback test server) or `HttpOverrides.global = MyMockHttpOverrides();` inside `setUpAll()` or `main()` without restoring it. In a single-isolate bundle, that leaks to every subsequent suite (turning expected 400s into real network errors/timeouts or vice versa).
  - Even `HttpOverrides.runZoned(...)` only scopes the zone of the test body if awaited cleanly inside it; top-level `HttpOverrides.global` assignment permanently mutates the isolate.
- **Single-isolate:** **Breaks.** | **Multi-isolate (1 process):** Isolated (Dart `dart:io` statics are per-isolate). | **1 process/suite:** Isolated.

### 4.8 Timers, Zones, and Error Handlers
- **Mechanics:**
  - `AutomatedTestWidgetsFlutterBinding.runTest()` (`binding.dart:2582-2625`) creates a `FakeAsync()` per test and stores it in `_currentFakeAsync`. Real async operations inside `runAsync()` (`binding.dart:2390-2412`) fork a zone delegating timers to `_rootDelegate` (`binding.dart:2474-2488`).
  - `_runTest()` (`binding.dart:1787-1792`) saves `_oldExceptionHandler = FlutterError.onError` and replaces `FlutterError.onError`; `postTest()` (`binding.dart:2235-2236`) restores it.
  - The bootstrap registers a top-level `ReceivePort errorPort` with `Isolate.current.setErrorsFatal(false)` and `Isolate.current.addErrorListener(errorPort.sendPort)` (`flutter_platform.dart:219-231`).
  - `debugPrint` is overwritten by `TestWidgetsFlutterBinding` (`binding.dart:1087`) and checked by `debugAssertAllFoundationVarsUnset()` (`binding.dart:2052-2057`).
- **Failure modes:**
  - **Uncaught async errors & unclosed real `Timer`s:** In a single isolate, an orphaned real timer or `StreamSubscription` created inside `runAsync()` or a top-level helper survives past suite A’s completion and fires during suite B — failing suite B with an unrelated error or hanging the process.
  - **`FlutterError.onError` / `PlatformDispatcher.instance.onError`:** If suite A fails inside `testBody`, `_shouldVerifyInvariants` stays `false` (`binding.dart:2002-2009, 2201`). While `postTest()` restores `FlutterError.onError`, it does **not** restore `PlatformDispatcher.instance.onError`, `Zone.current` overrides, or user `runZonedGuarded` wrappers installed in `main()`.
  - **Open `ReceivePort`s:** Prevent an isolate (or even a lightweight engine shell, per `flutter/flutter#146603`) from shutting down cleanly.
- **Single-isolate:** **Breaks** easily on leaked timers/streams/error handlers. | **Multi-isolate (1 process):** Isolate-level timers/zones are isolated, though leaked `ReceivePort`s can stall shutdown of the isolate/worker (`flutter/flutter#146603`). | **1 process/suite:** OS kills process cleanly once suite finishes.

### 4.9 Plugin Mock Handlers (`TestDefaultBinaryMessengerBinding`)
- **Critical discrepancy in Flutter 3.50.4 source:**
  The docstrings on `setMockMessageHandler`, `setMockDecodedMessageHandler`, `setMockMethodCallHandler`, `setMockStreamHandler`, and `checkMockMessageHandler` in `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/test_default_binary_messenger.dart:204, 247, 295, 356, 414` **all claim**:
  > *"Registered callbacks are cleared after each test."*

  **In actual implementation, they are NOT cleared after each test:**
  - `setMockMessageHandler()` (`test_default_binary_messenger.dart:218-226`) simply writes to `_outboundHandlers[channel]` and `_outboundHandlerIdentities[channel]` with **no** `addTearDown`.
  - `setMockStreamHandler()` (`test_default_binary_messenger.dart:364-380`) calls `addTearDown(controller.close)` and `addTearDown(sub.cancel)`, but does **not** clear the registered method-call handler.
  - `TestWidgetsFlutterBinding.postTest()` (`binding.dart:2243-2251`) **only** clears `SystemChannels.accessibility` if its identity matches `_announcementHandler`.
  - `AutomatedTestWidgetsFlutterBinding.initInstances()` (`binding.dart:2300`) calls `binding.mockFlutterAssets()` (`_binding_io.dart:31-73`), which installs persistent handlers on `SystemChannels.navigation` and `'flutter/assets'`.
- **Failure:** Any test suite that mocks a plugin channel (e.g., `shared_preferences`, `path_provider`, `url_launcher`, `flutter/platform`) in `setUpAll()` or a test body without explicitly clearing it in `tearDown()` **leaks that handler into every subsequent test file in the same isolate** — or overwrites `'flutter/assets'` / `SystemChannels.navigation` permanently for the rest of the bundle.
- **Single-isolate:** **Breaks severely.** | **Multi-isolate (1 process):** Isolated (each isolate has its own `TestDefaultBinaryMessengerBinding._instance`). | **1 process/suite:** Isolated.

### 4.10 `tearDown`, Resource Leaks, and Memory Growth Across Suites
- **Failure:**
  - In a **single-isolate bundle**, leaked widgets/controllers, unclosed `StreamController`s, `AnimationController`s, `FocusNode`s, `ImageCache` decoded bitmaps, static listener lists, and global `ChangeNotifier`s accumulate in memory and trigger cross-suite invariant failures (`debugAssertNoTransientCallbacks`, `TimersPending`, `outstandingSemanticsHandles`) or OOMs on large suites.
  - In a **multi-isolate single-process runner**, Dart isolate heaps are garbage-collected/freed when an isolate terminates, **but**:
    - Engine-side resources (Skia/Impeller caches, decoded font tables, platform thread caches, native assets, leaked `ReceivePort`s as in `flutter/flutter#146603`) persist across isolates inside the same `flutter_tester` OS process.
    - Memory fragmentation / RSS high-water mark stays elevated for the lifetime of the worker process.
    - A native segfault / `SIGABRT` / `exit(code)` call in one test suite kills the **entire** `flutter_tester` process and crashes any sibling isolates executing concurrently inside that worker.
- **Single-isolate:** **Severe risk.** | **Multi-isolate (1 process):** **Moderate risk** (needs worker recycling, crash isolation/retry, and timeout killing). | **1 process/suite:** Lowest risk; OS guarantees full reclamation and crash containment.

---

## 5. Implications for Flux’s `flux test` Design

1. **Do NOT use synthetic single-isolate bundling as the default.** It breaks semantic parity with `flutter test` across `TestWidgetsFlutterBinding` singletons, `TestDefaultBinaryMessenger` (whose mock handlers are *not* auto-cleared despite its docstrings), `test_compat.dart`’s `_isTearDownForTestFileConfigured`, `HttpOverrides.global`, `goldenFileComparator`, nested `flutter_test_config.dart`, `async main()`, `--name` filtering, and user static state. (At most, bundling could ever be an explicit opt-in flag in a future phase, never default behavior.)
2. **Primary safe optimization target: compilation + warm kernel cache (`frontend_server` `--initialize-from-dill` + resident compilation).** Every suite still gets its own isolated Dart runtime. Note the `test_compiler.dart` lesson: serialize `recompile`→`accept`→`reset` per `frontend_server`, snapshot `output.dill` per suite, keep the largest superset `.dill` in cache, and kill/restart on compile errors.
3. **For execution isolation:**
   - **One `flutter_tester` OS process per suite (concurrent pool `-j`)** is the safest, public-CLI baseline with 100% parity (including `Directory.current`, native crashes, FFI globals, memory reclamation, and zero reliance on undocumented engine symbols).
   - **Pure `Isolate.spawnUri` inside `flutter_tester` does NOT give child isolates a Flutter engine shell (`dart:ui`)** — which is why Flutter’s own `--experimental-faster-testing` had to call the internal C symbols `LoadLibraryFromKernel`, `LookupEntryPoint`, and `Spawn`.
   - **Reusing `flutter_tester` via internal `Spawn` symbols** should only be considered if Phase Profiling (`profile-garage-app-flutter-test`) proves `flutter_tester` *process startup* (not `frontend_server` compilation or `flutter_tools` overhead) is still a dominant bottleneck after eliminating `flutter_tools` and warming `.dill` caches — and even then, it would require runtime symbol probing, worker recycling, `Directory.current`/crash fallback handling, and transparent fallback to one-process-per-suite.

---

## Sources

### Local SDK & Pub-Cache Primary Sources (Flutter 3.50.4 / Dart 3.14.4)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/commands/test.dart` (lines 99–103, 516–531, 612–660, 733–761)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/runner.dart` (lines 214–789)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/test_compiler.dart` (lines 1–340)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/compile.dart` (lines 395–396, 816–1035, 1177–1212)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/flutter_platform.dart` (lines 140–280, 795–865)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/flutter_tester_device.dart` (lines 88–255)
- `/opt/homebrew/share/flutter/packages/flutter_tools/lib/src/test/test_config.dart` (lines 1–37)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/binding.dart` (lines 107–132, 1082–1305, 1787–1792, 1951–2277, 2299–2327, 2390–2488, 2582–2672)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/_binding_io.dart` (lines 17–100)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/widget_tester.dart` (lines 148–208)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/goldens.dart` (lines 194–244)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/_goldens_io.dart` (lines 68–132)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/test_compat.dart` (lines 28–50, 277–304)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/test_default_binary_messenger.dart` (lines 54–65, 133–147, 204–226, 247, 295, 356–380, 414–415)
- `/opt/homebrew/share/flutter/packages/flutter_test/lib/src/window.dart` (lines 179–219, 711–713)
- `/opt/homebrew/share/flutter/packages/flutter/lib/src/scheduler/binding.dart` (lines 403–406)
- `/opt/homebrew/share/flutter/packages/flutter/lib/src/widgets/binding.dart` (lines 553–560)
- `/opt/homebrew/share/flutter/bin/cache/artifacts/engine/darwin-x64/flutter_tester` (`--help` output; `nm -gU` symbol export check)
- `/Users/lynicis/.pub-cache/hosted/pub.dev/test_api-0.7.14/lib/src/backend/declarer.dart` (lines 64–89, 346–370, 438–485)
- `/Users/lynicis/.pub-cache/hosted/pub.dev/test_core-0.6.20/lib/src/runner/vm/platform.dart` (lines 381–443)

### Primary Web References (surfaced via search)
- `VeryGoodOpenSource/very_good_cli` test command docs & `bricks/test_optimizer` (`https://cli.vgv.dev/docs/commands/test`)
- `VeryGoodOpenSource/very_good_cli` issues `#1829` (golden comparator / duplicate & new golden failures), `#947` (CI/Melos cache race conditions with `.test_optimizer.dart`), `#772` & `#773` (discrepancies between `flutter test` and `very_good test`)
- `flutter/flutter` issues `#146603` (lightweight engine shutdown blocked by open `ReceivePort`s), `#160685` (integration test timeouts for `--experimental-faster-testing`), `#168268` (mixed performance/concurrency results), `#190784` (project `package:` URI resolution failure under `--experimental-faster-testing`)
- `dart-lang/test` issue `#1567` (per-test-file loading/isolate overhead vs. global-state isolation guarantees)
