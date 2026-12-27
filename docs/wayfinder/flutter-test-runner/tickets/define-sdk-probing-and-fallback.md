---
id: define-sdk-probing-and-fallback
title: Define SDK capability probing and fallback boundaries
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - map-flutter-tools-orchestration
blocks:
  - design-cli-and-reporter-ux
  - design-runner-ci-and-benchmarks
---

## Question

Informed by [Map how flutter_tools orchestrates frontend_server and flutter_tester](map-flutter-tools-orchestration.md), define the exact v1 fast-path vs fallback boundary:

- Which flags, configs, and project features trigger transparent fallback to `flutter test --no-pub` (e.g., `dart_test.yaml`, `--coverage`, `--update-goldens`, `--platform chrome`, `--dart-define`, integration tests, custom shaders/l10n)?
- How does Flux probe the installed Flutter SDK's binaries, snapshots, and flags across macOS, Linux, and Windows to degrade safely across Flutter 3.x releases?
- How is fallback communicated to the user (silent by default with `-v` reason vs explicit one-line notice)?

## Resolution

Use **Flutter Fallback** for the entire invocation if any selected Test Suite, requested option, project configuration, or required SDK capability is unsupported. Decide before executing user test code. Never split a run between Flux and Flutter.

### V1 eligibility

| Run directly in Flux | Delegate to `flutter test --no-pub` |
| --- | --- |
| Headless VM unit and widget tests, nearest `flutter_test_config.dart`, golden comparisons and `--update-goldens` | Web, device or integration targets, coverage and debugging/VM service modes |
| `--dart-define`, explicit and default flavors, already-generated localization | Applicable `dart_test.yaml`, required generation Flux cannot perform, unrecognized or unsupported Flutter options |
| Assets, fonts, framework and package shaders, supported custom shaders and native asset hooks | Unsupported asset transformations, shader or hook requirements, or incompatible SDK/tool protocols |

Check the **selection**, not just the project tree: a sibling `integration_test/` does not disqualify `test/`. Neither `generate: true` nor `l10n.yaml` alone disqualifies an app with generated sources. Preserve the [profiled garage-app workflows](../research/garage-app-profiling.md), including `material_ui` shaders, `sqlite3`, and `objective_c`. A missing import or failed build is not by itself evidence of incompatibility.

[Design CLI targeting, flags, and reporter UX](design-cli-and-reporter-ux.md) owns the remaining selector and reporter option set. [Design Rust asset, shader, and native-assets hook pipeline](design-assets-shaders-and-native-hooks.md) owns the supported asset and hook formats. Do not silently ignore unsupported behavior.

### Capability check

1. Use the same Flutter launcher as delegation (`FLUTTER_ROOT`, then `PATH`). Resolve one SDK root; do not mix tools from different SDKs. If a wrapper obscures the root, delegate through it. If there is no launcher, report the existing discovery error.
2. Check the [host-specific artifacts](../research/flutter-tools-orchestration.md) needed for this run: bundled Dart and `dartaotruntime`, the Dart SDK's `frontend_server_aot.dart.snapshot`, patched SDK and platform kernel, `flutter_tester`, ICU data, and required shader, font and hook tools. Use `darwin-x64` for both macOS architectures, matching `linux-<arch>` or `windows-<arch>` elsewhere, and `.exe` for Windows binaries.
3. Test behavior, not a Flutter version range or `--help` output. On a cache miss, use a disposable Flux-owned Test Bootstrap with no project Test Suite or `flutter_test_config.dart`. Exercise the required compiler flags, incremental compile and dependency reporting, and a headless engine run through the `RemoteListener` handshake and completion. Bound the probe and discard its output. If compatibility cannot be established, delegate before launching any real suite.
4. Cache successful checks by host, SDK root and framework/engine/Dart identity, relevant artifact fingerprints, resolved protocol packages (including `test_api` and `stream_channel`), and Flux probe version. Recheck on changes or when a run needs capabilities not previously verified. A probe result never substitutes for a test result.

### Execution and reporting

- Delegate once from the project root, forwarding Flutter arguments and targets in order, excluding Flux-only controls. Preserve the child's streams and exit status. Only `-v` adds a reason on stderr, e.g. `flux: using flutter test --no-pub (coverage requested)`. Never echo define values.
- Only pre-execution incompatibility permits delegation. [Finalize the Flutter test runner architecture and rollout](finalize-runner-architecture.md) sets the cutoff at the first project build hook or real Test Bootstrap launch, whichever comes first. Hooks, configuration and suite registration can have side effects before the first test result. Never replay the run after that point, even on a protocol failure or worker crash.
- Keep ordinary compiler diagnostics, test failures and crashes visible. Follow [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md) for compile-error isolation and stateless compilation when the Compiler Daemon is unavailable. Neither is Flutter Fallback.
