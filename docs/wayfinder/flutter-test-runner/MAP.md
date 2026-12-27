---
id: flutter-test-runner
title: Speed up Flutter flux test runner
labels:
  - wayfinder:map
status: closed
tracker: local-markdown
---

## Destination

A validated architecture and implementation-ready design spec for Flutter `flux test`, backed by phase profiling and a working throwaway prototype. Require ≥2× speedup over `flutter test --no-pub` on warm single-suite repeats and incremental developer runs, with separate validation for larger selections.

## Notes

- **Domain**: Flutter test execution in Flux (`flux test` for Flutter projects, currently delegating to `flutter test --no-pub` in `src/commands/mod.rs`).
- **Skills every session should consult**: `grilling`, `domain-modeling` (and `research` for research tickets; `prototype` for prototype tickets).
- **Standing preferences**:
  - Orchestrate the installed Flutter SDK's low-level binaries (`frontend_server`, `flutter_tester`, `flutter_patched_sdk`, `dart`) directly from Rust, bypassing `flutter_tools`.
  - Guarantee semantic parity for headless VM widget & unit tests (including assets, fonts, and `flutter_test_config.dart`); transparently fall back to `flutter test --no-pub` for unsupported modes or incompatible SDK versions.
  - Always execute every selected test by default (no silent test-result skipping).
  - Target macOS, Linux, and Windows across modern stable Flutter releases (local reference SDK: Flutter 3.50.4 / Dart 3.14.4 at `/opt/homebrew/share/flutter`; reference benchmark app: `/Users/lynicis/Projects/garage-app`, always tested on disposable copies).
- **Working terminology** (settled terms live in root [GLOSSARY.md](../../../GLOSSARY.md); promote remaining terms lazily as they crystallize):
  - *Cold run*: empty Flux test cache (fresh checkout / post-`flux clean`).
  - *Warm run*: populated build/compiler caches with no source edits since the last run.
  - *Incremental run*: populated caches with one or a few Dart source/test files edited.
- **Local-markdown tracker convention**:
  - Child tickets live in `tickets/*.md` with YAML frontmatter (`id`, `title`, `labels`, `status`, `assignee`, `parent`, `blocked_by`, `blocks`).
  - Frontier = tickets with `status: open`, `assignee: null`, and every ticket in `blocked_by` having `status: closed`.
  - Research artifacts live in `research/*.md` (local instead of pushing throwaway branches to public `origin`).

## Decisions so far

<!-- Populated as tickets close: one line per closed ticket linking to the ticket -->

- [Map how flutter_tools orchestrates frontend_server and flutter_tester](tickets/map-flutter-tools-orchestration.md): `flutter_tester` runs directly without `flutter_tools` using resident `frontend_server_aot` incremental `.dill` compilation, generated `RemoteListener` WebSocket bootstraps, and `unit_test_assets`. ([research report](research/flutter-tools-orchestration.md))
- [Audit multi-suite test bundling and isolate reuse trade-offs](tickets/audit-test-bundling-and-isolate-reuse.md): Avoid default single-isolate bundling due to parity bugs; isolate suites per process/engine while sharing warm `frontend_server` incremental kernel compilation. ([research report](research/test-bundling-and-isolate-reuse.md))
- [Decide test isolation vs bundling semantics](tickets/decide-isolation-vs-bundling.md): Guarantee per-suite OS process isolation by default across all Flutter project test suites (no single-isolate bundling in v1); allow internal-symbol multi-isolate reuse only if profiling proves OS process startup blocks ≥2×, with runtime probing, an opt-out flag, and crash-only standalone retry. ([ADR 0001](../../adr/0001-per-suite-process-isolation-for-flutter-tests.md))
- [Profile flutter test --no-pub phase breakdown on garage-app](tickets/profile-garage-app-flutter-test.md): Measured `dashboard/widgets/` (`18.7 s` cold / `7.73 s` warm, 69 tests, `unverified_email_nudge_test` `4.91 s` floor), single-file (`1.95 s` warm & 1-line edit; `~1.3 s` wrapper + cold 81 MB dill load), and full `test/` (`51.9 s`, 145 suites, `28.6 s` serialized compile, `-j 5`); OS process boot does **not** block v1 per-suite isolation, and native assets hooks (`sqlite3`, `objective_c`) + `material_ui` shaders are required. ([profiling report](research/garage-app-profiling.md))
- [Choose compilation and engine orchestration architecture](tickets/choose-orchestration-architecture.md): Share a compiled **Test Bootstrap** across isolated workers, with a per-project **Compiler Daemon**, stateless compilation when needed, and slowest-first scheduling. ([ADR 0002](../../adr/0002-dispatcher-dill-and-compiler-daemon-architecture.md))
- [Define SDK capability probing and fallback boundaries](tickets/define-sdk-probing-and-fallback.md): Cache successful capability probes; delegate the whole invocation on unsupported requests or incompatible SDKs before user test code runs, explain only with `-v`, and never replay started suites.
- [Design CLI targeting, flags, and reporter UX](tickets/design-cli-and-reporter-ux.md): Support multiple targets, name filters and concurrency, with compact or expanded Flux output and Flutter exit statuses. Delegate machine output to Flutter; expose `--no-daemon`, `--no-cache`, `--flutter` and `-v`.
- [Prototype core Rust driver against garage-app](tickets/prototype-rust-driver.md): Keep the Compiler Daemon for local edits. Require full dashboard parity and timing, but treat its speedup as advisory because of a real-time wait.
- [Design cache layout, invalidation, and flux clean integration](tickets/design-cache-layout-and-invalidation.md): Fingerprint project-local build inputs, retain up to five kernels within 512 MiB, and refuse cleanup during active runs.
- [Design per-project Compiler Daemon lifecycle, IPC, and recovery](tickets/design-compiler-daemon-lifecycle.md): Keep one compiler warm for 10 idle minutes, serialize compilation but not test execution, and recover once without the daemon on infrastructure failure.
- [Define cross-platform runner checks and benchmark validity](tickets/design-runner-ci-and-benchmarks.md): Gate PRs on three-OS parity and releases on controlled benchmarks: ≥2× for warm single-suite repeats and each developer edit, ≥1.25× for the warm full project.
- [Research Dart native-assets hooks and test bundle format](tickets/research-native-assets-and-bundle-format.md): Hook cache hits still incur native installation; wildcard discovery does not imply a bundle rewrite. Flux and Flutter disagree on the dev dependency graph key. ([research report](research/native-assets-and-bundle-format.md))
- [Define package graph compatibility for Flutter tests](tickets/define-test-package-graph-compatibility.md): `flux get` writes and repairs `devDependencies`; direct and delegated Flutter tests require the same valid on-disk graph.
- [Design Rust asset, shader, and native-assets hook pipeline](tickets/design-assets-shaders-and-native-hooks.md): Rust prepares the Test Bundle alongside compilation, validating hook execution, native installation and asset assembly independently.
- [Finalize the Flutter test runner architecture and rollout](tickets/finalize-runner-architecture.md): The [implementation-ready spec](spec.md) assigns one coordinator per invocation and keeps Flutter as the default until every release gate passes.

## Not yet specified

None.

## Out of scope

- **Pure-Dart standalone runner (`src/dart_test/`)**: Expanding or replacing the SDK-free Rust Dart interpreter is out of scope for this map; focus stays strictly on Flutter projects.
- **Flux's own Cargo test suite (`cargo test`)**: Improving Rust development test times is outside `flux test`.
- **SDK-free Flutter engine or Dart VM reimplementation**: Real Flutter widget tests will drive the installed Flutter SDK's compiler and headless engine rather than reimplementing Flutter/Dart in Rust.
- **Silent test-result skipping / affected-only execution by default**: `flux test` must run every selected test by default; opt-in test result caching or affected-test selection is deferred to a separate future effort.
- **Web (`--platform chrome`), device/emulator integration tests, and coverage instrumentation in v1**: Supported via transparent fallback to `flutter test --no-pub` rather than native v1 implementation.
- **Synthetic single-isolate test bundling (`very_good_cli`-style) in v1**: Explicitly omitted by [Decide test isolation vs bundling semantics](tickets/decide-isolation-vs-bundling.md) due to real-world widget test parity failures (`goldenFileComparator`, `TestDefaultBinaryMessenger`, `TestWidgetsFlutterBinding`, `async main()`).
