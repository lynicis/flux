# `flutter test --no-pub` Phase Profiling on `garage-app`

**Ticket:** [Profile flutter test --no-pub phase breakdown on garage-app](../tickets/profile-garage-app-flutter-test.md)  
**Date:** 2026-12-26  
**Target repo:** `/Users/lynicis/Projects/garage-app` at commit `8bb755f7f1e` (profiled on a 44 MB disposable `rsync` copy in `/tmp/garage-app-profile.c4CGtd`, excluding `.git`, `.worktrees`, `workers`, `graphify-out`, `ios`, `store-screenshots`, `store-assets`, `.idea`, `.omp`, `.vscode`; original checkout untouched)  
**SDK:** Flutter `3.50.4` (`stable`, framework `fd84ba6db8`, engine `9cd60c2018`), Dart `3.14.4`  
**Host:** Apple M5 (10 cores, 16 GB RAM, macOS `27.3.1`)

---

## Executive Summary

- **Full `test/` passed 145/145 suites cleanly** (`1,349` passed, `6` skipped, `0` failed) in **`51.93 s`** (`-v`) / **`49.07 s`** (`--reporter json`).
- **Warm repeat overhead is dominated by three distinct bottlenecks — NOT just `flutter_tools` startup:**
  1. **Single-file runs (`vehicle_header_test.dart`, warm median `1,945 ms`)**: **`~1,300 ms` (68%)** is overhead *outside* `flutter_tester` boot & test execution (`flutter_tools` Dart VM startup `245 ms`, native-asset hook check + unconditional `xcrun lipo/otool/install_name_tool/codesign` `83 ms`, wildcard asset manifest rerun `91 ms`, plugin scan of 68 plugins + `test_core` init `98 ms`, cold `frontend_server_aot` spawn + 81 MB `cache.dill.track.dill` load `583 ms`, shutdown `182 ms`). A 1-line edit to either test or `lib/` takes the **exact same time** (`1,894–1,962 ms`, compile `577–597 ms`).
  2. **12-file benchmark directory (`dashboard/widgets/`, 69 tests, warm median `7,731 ms`)**: A **single slow test** (`UnverifiedEmailNudge an externally verified session clears the nudge after confirmation`, **`4,148 ms`**; full suite **`4,912 ms`**) sits on the critical path and is queued 7th (`t6`), starting at `t = 2,191 ms`. **No runner that runs every test faithfully can finish this directory in under `4.91 s`.**
  3. **Full `test/` (145 suites, warm `51,930 ms`)**: Serialized `frontend_server` compilation takes **`28.62 s`**, while default `package:test_core` concurrency is only **`-j 5`** (`max(1, Platform.numberOfProcessors ~/ 2)` on 10 cores). Combined `flutter_tester` time is **`184.28 s`** (`65.53 s` boot + `115.83 s` test execution + `4.21 s` teardown).
- **Flutter's own `--experimental-faster-testing` (single-VM multi-isolate) is 1.71× *slower* than default warm** (`13.13 s` / `13.23 s` vs `7.73 s`) because it rebuilds `child_test_isolate_spawner.dill` (`82 MB`) and `root_test_isolate_spawner.dill` (`29 MB`) on every run.
- **Native assets / Dart build hooks are a real v1 requirement on `garage-app`**: `drift` / `drift_dev` → `sqlite3-3.9.3` emits `libsqlite3.dylib` (`1.8 MB`) and `shared_preferences_foundation` / `path_provider_foundation` → `objective_c-9.6.4` emits `objective_c.dylib` (`252 KB`). Cold hook compilation + download/build takes **`2,537 ms`**; warm runs still spend **`60–67 ms`** re-running `xcrun lipo`/`otool`/`install_name_tool`/`codesign`.
- **Note on README count:** `garage-app` at `bcb58941007` (README) had 67 tests (`12.86 s` median on Flutter 3.50.3). At `8bb755f7f1e` (current HEAD), `test/ui/features/dashboard/widgets/` has **69 tests** across 12 files (`7.73 s` median on Flutter 3.50.4).

---

## 1. End-to-End Summary Table

All timings measured with `time.monotonic()` in [`profile_flutter_test.py`](file:///Users/lynicis/.gemini/antigravity-cli/brain/349babba-2c32-44fe-9c13-0ce9f1cc683e/scratch/profile_flutter_test.py).

| Scenario | Target | Mode | Samples (ms) | Median / Wall (ms) | Result |
|---|---|---|---:|---:|---|
| 1a. Cold (no `build/`, no `hooks_runner/`) | `dashboard/widgets/` (12 files) | plain | `18703.3` | **18,703 ms** | 69 pass, rc 0 |
| 1b. Cold (no `build/`, no `hooks_runner/`) | `dashboard/widgets/` (12 files) | `-v` trace | `13479.55` | **13,480 ms** | 69 pass, rc 0 |
| 1c. Warm repeat | `dashboard/widgets/` (12 files) | plain (3×) | `7730.6`, `7789.78`, `7700.88` | **7,731 ms** | 69 pass, rc 0 |
| 1d. Warm repeat | `dashboard/widgets/` (12 files) | `-v` trace | `7647.47` | **7,647 ms** | 69 pass, rc 0 |
| 1e. Warm repeat | `dashboard/widgets/` (12 files) | `--reporter json` | `7667.83` | **7,668 ms** | 69 pass, rc 0 |
| 1f. Warm repeat (`--experimental-faster-testing`) | `dashboard/widgets/` (12 files) | plain (2×) | `13132.4`, `13231.38` | **13,182 ms** | 69 pass, rc 0 |
| 2a. Warm single pure widget | `vehicle_header_test.dart` (1 file) | plain (3×) | `2075.22`, `1893.63`, `1945.22` | **1,945 ms** | 2 pass, rc 0 |
| 2b. Warm single pure widget | `vehicle_header_test.dart` (1 file) | `-v` trace | `1925.02` | **1,925 ms** | 2 pass, rc 0 |
| 2c. Warm single pure widget | `vehicle_header_test.dart` (1 file) | `--reporter json` | `1865.12` | **1,865 ms** | 2 pass, rc 0 |
| 2d. Incremental 1-line test edit | `vehicle_header_test.dart` (1 file) | plain / `-v` | `1961.98` / `1965.77` | **1,962 ms** | 2 pass, rc 0 |
| 2e. Incremental 1-line `lib/` edit | `vehicle_header.dart` → test | plain / `-v` | `1893.93` / `1875.57` | **1,894 ms** | 2 pass, rc 0 |
| 2f. Warm single Drift/SQLite widget | `add_inspection_sheet_test.dart` (1 file) | plain (3×) | `2952.51`, `2891.58`, `2929.68` | **2,930 ms** | 7 pass, rc 0 |
| 2g. Warm single Drift/SQLite widget | `add_inspection_sheet_test.dart` (1 file) | `-v` trace | `3125.14` | **3,125 ms** | 7 pass, rc 0 |
| 2h. Warm single Drift/SQLite widget | `add_inspection_sheet_test.dart` (1 file) | `--reporter json` | `3159.7` | **3,160 ms** | 7 pass, rc 0 |
| 3a. Full `test/` warm | `test/` (145 files) | `-v` trace | `51930.36` | **51,930 ms** | 1,349 pass, 6 skip, rc 0 |
| 3b. Full `test/` warm | `test/` (145 files) | `--reporter json` | `49069.79` | **49,070 ms** | 1,349 pass, 6 skip, rc 0 |

*Note on 1a vs 1b:* The first-ever cold run (`18,703 ms`) also populated OS filesystem caches and any first-time pub/sqlite3 download cache; the second cold run (`13,480 ms`) had cold `build/` and cold `.dart_tool/hooks_runner/` with warm OS page cache.

---

## 2. Phase Breakdown from `-v` Traces

Cumulative timestamps (`t=0` at process launch) parsed from `[+NNN ms]` lines, cross-checked against `flutter_tools`'s own `Runtime for phase ...` summary lines at the end of `-v`.

### 2.1 Pre-Execution Phases (`t=0` → First `frontend_server` `accept`)

| Phase | Cold 12-file (`13,480 ms`) | Warm 12-file (`7,647 ms`) | Warm 1-file pure (`1,925 ms`) | Edit test 1-file (`1,966 ms`) | Edit `lib/` 1-file (`1,876 ms`) | Warm 1-file Drift (`3,125 ms`) | Warm full 145-file (`51,930 ms`) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Shell + Dart VM startup (`t=0` → 1st trace) | 243 ms | 251 ms | 245 ms | 250 ms | 246 ms | 251 ms | 246 ms |
| Artifact checks, `git log`, discovery (`files_found`) | 32 ms | 30 ms | 22 ms | 26 ms | 25 ms | 27 ms | 55 ms |
| Pre-hook setup (`xcrun --find clang/ar/ld`, etc.) | 62 ms | 59 ms | 62 ms | 64 ms | 62 ms | 67 ms | 58 ms |
| Build hooks (`hooks_start` → `hooks_end`) | **2,537 ms** | 23 ms | 23 ms | 34 ms | 23 ms | 26 ms | 22 ms |
| Native asset `lipo`/`otool`/`install_name_tool`/`codesign` | 69 ms | 63 ms | 60 ms | 68 ms | 63 ms | 67 ms | 60 ms |
| Asset bundle + `impellerc` (`copy_native_end` → `run_test_pkg`) | 260 ms | 88 ms | 91 ms | 98 ms | 87 ms | 90 ms | 86 ms |
| `test_core` start + 68-plugin scan + registrant check | 132 ms | 134 ms | 98 ms | 104 ms | 90 ms | 104 ms | 326 ms |
| `frontend_server_aot` spawn + 1st compile (`first_compile_cmd` → `first_accept`) | **3,693 ms** | **543 ms** | **518 ms** | **528 ms** | **517 ms** | **532 ms** | **1,039 ms** |
| **Total `t=0` → first suite ready to launch** | **7,033 ms** | **1,195 ms** | **1,123 ms** | **1,177 ms** | **1,116 ms** | **1,167 ms** | **1,896 ms** |

*Notes on cold build hooks (`2,537 ms`):*
- `objective_c-9.6.4/hook/build.dart`: kernel compile `541 ms` + execute `347 ms` (`≈ 888 ms`).
- `sqlite3-3.9.3/hook/build.dart`: kernel compile `545 ms` + execute `1,043 ms` (`≈ 1,588 ms`).
- `Manifest contained wildcard assets. Inserting missing file into build graph to force rerun. for more information see #56466.` triggers on **every** run (including warm) because `pubspec.yaml` declares directory entries (`assets/data/`, `assets/illustrations/`).

### 2.2 Compilation, `flutter_tester` Execution, and Shutdown

| Metric | Cold 12-file | Warm 12-file | Warm 1-file pure | Warm 1-file Drift | Warm full 145-file |
|---|---:|---:|---:|---:|---:|
| Suites / `flutter_tester` PIDs launched | 12 | 12 | 1 | 1 | 145 |
| Max concurrent active PIDs (`-j` default) | 5 | 5 | 1 | 1 | 5 |
| **`flutter_tools` `Compile` phase wall/combined** | 4,973 ms | 1,565 ms | 584 ms | 598 ms | **28,615 ms** |
| 1st compile (`Compiling ... took`) | 3,750 ms | 601 ms | 583 ms | 597 ms | 1,108 ms |
| Subsequent compiles (min / median / p95 / max) | 49 / 86 / 257 / 374 ms | 38 / 46 / 268 / 364 ms | — | — | 33 / 139 / 413 / 1,108 ms |
| Compile wall span (1st start → last end) | 6,476 ms | 3,150 ms | — | — | 47,663 ms |
| **`flutter_tools` `Run` phase wall** | 6,242 ms | 6,286 ms | 625 ms | 1,784 ms | **49,263 ms** |
| **`flutter_tools` `Run` phase combined** | 17,507 ms | 17,649 ms | 625 ms | 1,784 ms | **184,276 ms** |
| `pid` → WS connected (min / med / p95 / max / sum) | 200 / 354 / 478 / 499 / 4,114 ms | 199 / 323 / 463 / 466 / 4,075 ms | 266 ms | 278 ms | 192 / 389 / 753 / 2,006 / **65,532 ms** |
| WS connected → done (min / med / p95 / max / sum) | 397 / 619 / 3,068 / 4,877 / 13,177 ms | 377 / 637 / 3,091 / 4,912 / 13,330 ms | 354 ms | 1,500 ms | 26 / 498 / 2,365 / 15,789 / **115,834 ms** |
| Terminate → finished (min / med / p95 / max / sum) | 3 / 4.5 / 18 / 22 / 78 ms | 2 / 3.5 / 6.5 / 7 / 47 ms | 2 ms | 5 ms | 0 / 5 / 235 / 464 / **4,207 ms** |
| `flutter_tools` `"flutter test" took` | 13,093 ms | 7,266 ms | 1,543 ms | 2,738 ms | 51,556 ms |
| Shutdown hooks (`test_pkg_exit` → process exit) | 229 ms (15 hooks) | 220 ms (15 hooks) | 182 ms (4 hooks) | 173 ms (4 hooks) | 897 ms (148 hooks) |

*Note on `-v` overhead:* Warm `-v` (`7,647 ms`) was within noise of plain median (`7,731 ms`). Full `test/` `-v` (`51,930 ms`) was ~2.86 s slower than `--reporter json` (`49,070 ms`), reflecting verbose trace emission across 4,250 lines and 145 suites.

### 2.3 `flutter_tools` `TestRunner` Wall vs `Compile` + `Run`

- **12-file warm (`7,647 ms`):** `TestRunner` = `7,011 ms`; `Compile` = `1,565 ms`; `Run` wall = `6,286 ms` (overlapped across 5 workers).
- **1-file pure warm (`1,925 ms`):** `TestRunner` = `1,288 ms`; `Compile` = `584 ms`; `Run` = `625 ms` (serial).
- **1-file Drift warm (`3,125 ms`):** `TestRunner` = `2,470 ms`; `Compile` = `598 ms`; `Run` = `1,784 ms` (serial).
- **145-file full warm (`51,930 ms`):** `TestRunner` = `51,280 ms`; `Compile` = `28,615 ms`; `Run` wall = `49,263 ms` (combined `184,276 ms`).

---

## 3. JSON Reporter: Actual Dart Test Execution Durations

| Target | Suites | Passed / Skipped / Failed | Suite `loading ...` (min / med / p95 / max / sum) | Test duration (min / med / p95 / max / sum) |
|---|---:|---:|---:|---:|
| `dashboard/widgets/` (warm) | 12 | 69 / 0 / 0 | 389 / 499 / 1,547 / 1,603 / 10,099 ms | 10 / 57 / 606 / **4,148** / 12,913 ms |
| `vehicle_header_test.dart` (warm) | 1 | 2 / 0 / 0 | 885 ms | 13 / 144 / 261 / 274 / 287 ms |
| `add_inspection_sheet_test.dart` (warm) | 1 | 7 / 0 / 0 | 982 ms | 32 / 139 / 462 / 542 / 1,380 ms |
| Full `test/` (warm) | 145 | 1,349 / 6 / 0 | 363 / 709 / 1,781 / 3,393 / 122,431 ms | 0 / 19 / 376 / **4,140** / 107,411 ms |

### Slowest Suites in `dashboard/widgets/` (Warm `-v`)

| Test # | Start (`ms`) | `pid`→WS (`ms`) | Run (`ms`) | Term (`ms`) | Suite |
|---:|---:|---:|---:|---:|---|
| `t6` | 2,191 | 270 | **4,912** | 3 | `ui/features/dashboard/widgets/unverified_email_nudge_test.dart` |
| `t2` | 621 | 466 | 1,601 | 2 | `ui/features/dashboard/widgets/add_inspection_sheet_test.dart` |
| `t3` | 621 | 275 | 1,277 | 6 | `ui/features/dashboard/widgets/mtv_management_bottom_sheet_test.dart` |
| `t10` | 3,676 | 327 | 1,266 | 3 | `ui/features/dashboard/widgets/update_odometer_sheet_test.dart` |
| `t5` | 2,104 | 385 | 740 | 5 | `ui/features/dashboard/widgets/event_feed_test.dart` |
| `t4` | 621 | 199 | 695 | 7 | `ui/features/dashboard/widgets/vehicle_switcher_sheet_test.dart` |
| `t7` | 2,728 | 318 | 579 | 4 | `ui/features/dashboard/widgets/mtv_status_card_test.dart` |
| `t9` | 3,277 | 262 | 516 | 3 | `ui/features/dashboard/widgets/inspection_status_card_test.dart` |
| `t1` | 621 | 451 | 492 | 3 | `ui/features/dashboard/widgets/verification_nudge_test.dart` |
| `t0` | 610 | 460 | 443 | 4 | `ui/features/dashboard/widgets/vehicle_header_projection_test.dart` |
| `t11` | 3,677 | 295 | 432 | 3 | `ui/features/dashboard/widgets/quick_utility_bar_test.dart` |
| `t8` | 3,217 | 367 | 377 | 4 | `ui/features/dashboard/widgets/vehicle_header_test.dart` |

*Slowest single test across the entire 1,349-test repository:* `UnverifiedEmailNudge an externally verified session clears the nudge after confirmation` (`4,140 ms` in full `test/`, `4,148 ms` in `dashboard/widgets/`).

### Slowest Suites in Full `test/` (Warm `-v`, Top 10)

| Test # | `pid`→WS (`ms`) | Run (`ms`) | Term (`ms`) | Suite |
|---:|---:|---:|---:|---|
| `t41` | 405 | **15,789** | 17 | `ui/goldens/screen_golden_test.dart` |
| `t82` | 608 | 5,982 | 8 | `acceptance/features/user-authentication_test.dart` |
| `t22` | 337 | 4,966 | 17 | `ui/features/dashboard/widgets/unverified_email_nudge_test.dart` |
| `t71` | 616 | 3,577 | 10 | `acceptance/features/telemetry_test.dart` |
| `t36` | 692 | 3,237 | 10 | `ui/features/onboarding/widgets/conversational_step_view_test.dart` |
| `t83` | 389 | 3,099 | 8 | `acceptance/features/virtual-odometer_test.dart` |
| `t86` | 469 | 2,486 | 72 | `acceptance/features/vehicle-catalog_test.dart` |
| `t142` | 672 | 2,407 | 1 | `tool/verify_cache_test.dart` |
| `t84` | 525 | 2,198 | 10 | `acceptance/features/vehicle-onboarding_test.dart` |
| `t43` | 447 | 2,068 | 26 | `core/router_test.dart` |

---

## 4. ADR-0001 Verdict: Does OS Process Startup Block ≥2× Speedup?

**Verdict: NO for v1. Keep per-suite `flutter_tester` OS process isolation.**

| Workload | Baseline (`flutter test --no-pub`) | Theoretical floor with per-suite OS processes | OS process boot share | Verdict |
|---|---:|---:|---|---|
| **Single pure widget** (`vehicle_header_test.dart`) | 1,945 ms (warm) / 1,894–1,962 ms (1-line edit) | **~620–750 ms** with warm resident compiler (`266 ms` boot + `354 ms` run + `~50–100 ms` incremental compile) | 266 ms (still **2.6–3.1×** faster!) | **Does NOT block ≥2×** |
| **12-file `dashboard/widgets/`** (69 tests) | 7,731 ms (warm, Flutter 3.50.4) / 12,860 ms (README, 3.50.3) | **~5.0–5.3 s** (strictly bounded by `t6` = `4,912 ms` Dart test time!) | 4,075 ms summed across 12 PIDs = **~408 ms** amortized on 10 cores (**~8%**) | **Does NOT block ≥2×; `t6` dominates** |
| **Full `test/`** (145 suites, 1,349 tests) | 51,930 ms (`-v`) / 49,070 ms (`json`) | **~20–26 s** (10 cores + LPT scheduling + warm/parallel compile; `screen_golden_test.dart` is `15.8 s` alone!) | 65,532 ms summed across 145 PIDs = **~6.6 s** amortized on 10 cores (**~35%** of combined `Run`, ~25–30% of projected ~22 s) | **Does NOT block ~2×, but is the main post-v1 ceiling** |

Key architectural takeaways for [Choose compilation and engine orchestration architecture](../tickets/choose-orchestration-architecture.md):
1. **A resident/warm `frontend_server` daemon is overwhelmingly worth evaluating** for single-file and incremental edits: eliminating the `518–598 ms` cold reload of the `81 MB` `cache.dill.track.dill` + `~700 ms` `flutter_tools` overhead turns a **`1.95 s`** single-file edit-test cycle into **`~0.67–0.75 s`** (**2.6–2.9×** faster) while keeping strict OS process isolation.
2. **Default concurrency matters:** `package:test_core` defaults to `cores ~/ 2` (`5` on a 10-core Apple M5). Raising default concurrency (e.g., to `ncpu` or adaptive) and scheduling slowest suites first (LPT from cached durations) cuts `dashboard/widgets/` from `7.73 s` → `~5.2 s` (`t6` starts at `t ≈ 0` instead of `t = 2.19 s`) and cuts `test/`'s execution phase roughly in half.
3. **Do NOT copy `--experimental-faster-testing`:** Flutter's in-tree single-VM multi-isolate flag ran **1.71× slower** (`13.23 s` vs `7.73 s`) because rebuilding its combined `82 MB + 29 MB` spawner `.dill` outweighed saving 12 process spawns.
4. **Re-open internal `Spawn` multi-isolate reuse only post-v1** if real-world benchmarks on 100+ suites show the `~6.6 s` amortized OS process boot blocking a >2.5× target after compiler warmth, concurrency, and LPT scheduling are in place.

---

## 5. `garage-app` Flutter Test Feature Inventory

| Feature | Present in `garage-app`? | Details |
|---|---|---|
| `flutter_test_config.dart` | **No** (0 files) | Verified across full `test/` tree. |
| `dart_test.yaml` | **No** (0 files) | Verified across full repo. |
| Pure `package:test` suites | **No** (0 of 145) | All 145 `*_test.dart` files import `package:flutter_test/flutter_test.dart`. |
| `pubspec.yaml` `uses-material-design` | **Yes** | Bundles `fonts/MaterialIcons-Regular.otf` (`1.6 MB`). |
| `pubspec.yaml` `generate: true` + `l10n.yaml` | **Yes** | Generated files (`lib/l10n/app_localizations*.dart`) are checked in / already present; `flutter test` did not invoke `gen-l10n`. |
| `pubspec.yaml` `default-flavor: dev` | **Yes** | Passes `-DFLUTTER_APP_FLAVOR=dev` to `frontend_server` and writes `build/test_cache/flavor.txt` (`dev`). |
| Project assets | **Yes** (wildcard dirs) | `assets/data/` (`inspection_taxonomy_v1.json` 16 KB, `vehicle_catalog.json` 118 KB), `assets/illustrations/` (`car_model_hero.webp` 51 KB). Wildcard dirs trigger Flutter `#56466` rerun on every `flutter test`. |
| Custom fonts | **Yes** (`Barlow`) | `Barlow-Regular.ttf` (400), `Barlow-Medium.ttf` (500), `Barlow-SemiBold.ttf` (600) in `FontManifest.json`. Loaded via `FontLoader` + `rootBundle` in `test/support/load_app_fonts.dart` and `test/ui/features/onboarding/widgets/welcome_content_test.dart`. |
| Transitive package assets & shaders | **Yes** | `packages/material_ui/shaders/ink_sparkle.frag` (`14 KB`, compiled by `impellerc`!), `shaders/ink_sparkle.frag` (`14 KB`), `shaders/stretch_effect.frag` (`9.3 KB`), `packages/flutter_local_notifications_web/web/notifications_service_worker.js` (`3.4 KB`), `NOTICES.Z` (`119 KB`). |
| **Native assets / Dart build hooks** | **Yes** (critical!) | Two hooks run for `macos_arm64`: `objective_c-9.6.4` (from `shared_preferences_foundation`, `path_provider_foundation` → `objective_c.dylib`, `252 KB`) and `sqlite3-3.9.3` (from `drift`, `drift_dev` → `libsqlite3.dylib`, `1.8 MB`). Written to `build/native_assets/macos/native_assets.json` and byte-identically copied to `build/unit_test_assets/NativeAssetsManifest.json` (`339 B`). |
| `NativeDatabase.memory()` (Drift/SQLite) | **Yes** | 39 `*_test.dart` files (41 files under `test/` total including helpers). Requires `libsqlite3.dylib` via `NativeAssetsManifest.json`. |
| Golden tests | **Yes** (2 files) | `test/ui/goldens/screen_golden_test.dart` (`15.8 s`, 112 PNGs under `test/ui/goldens/screens/`) and `test/design_system/golden_test.dart`. Both mutate `goldenFileComparator` to `TolerantGoldenComparator`. |
| Platform channel mocks | **Yes** | `setMockMethodCallHandler` in 9 files, `MethodChannel` in 7 files, `TestDefaultBinaryMessenger` in 2 files. |
| `rootBundle` / `FontLoader` | **Yes** | `rootBundle` in 3 files; `FontLoader` in 2 files. |
| `HttpOverrides` / `@Tags` / `@Timeout` / `@TestOn` / `dart:ffi` | **No** (0 files) | None used directly in `test/`. |
| `bdd_widget_test` acceptance tests | **Yes** | 17 `.feature` files / 17 generated `*_test.dart` files under `test/acceptance/features/` (via `build.yaml`). |
| `integration_test/` | **Yes** (6 files) | Separate from `test/`; fallback to `flutter test` per out-of-scope rules. |
| Plugins / `dart_plugin_registrant.dart` | **Yes** (68 plugins) | `flutter_tools` scans 68 plugins in `.flutter-plugins-dependencies` and keeps `.dart_tool/flutter_build/dart_plugin_registrant.dart` up to date. |
| `flux.yaml` scripts | **Yes** | `test:` runs `flutter test --coverage`; `verify:` runs `dart analyze && flutter test --coverage && dart run tool/check_use_case_coverage.dart`. |
