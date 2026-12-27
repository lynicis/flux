# Flutter `flux test` — architecture and rollout

Design handoff for [Speed up Flutter flux test runner](MAP.md), approved in [Finalize the Flutter test runner architecture and rollout](tickets/finalize-runner-architecture.md). This is a design decision, **not** approval to enable direct execution in a release. The linked decisions specify the individual formats, protocols and acceptance tests. This document governs their interaction.

## Contract and approach

Speed up repeated and edited headless VM tests in Flutter projects without changing which tests run, their isolation, diagnostics or exit status. Reuse builds, never test results. Keep standalone Dart execution unchanged. Delegate unsupported invocations as a whole to `flutter test --no-pub`; do not implement web, device, integration or coverage modes directly in v1.

[Choose compilation and engine orchestration architecture](tickets/choose-orchestration-architecture.md) separates the unit of compilation from the unit of execution. Compile one shared **Test Bootstrap** for the selection, but run each **Test Suite** in a fresh `flutter_tester` process. [Decide test isolation vs bundling semantics](tickets/decide-isolation-vs-bundling.md) rules out sharing an isolate: configuration, goldens, mocks and global state must not leak. Profiling did not justify shared engine processes, so the conditional crash retry in [Per-suite OS process isolation](../../adr/0001-per-suite-process-isolation-for-flutter-tests.md) does not apply.

Per-suite compilation repeated expensive work across large selections. A disk-only driver nearly met the edit target but paid to reload the kernel. Keep the [shared Test Bootstrap and per-project Compiler Daemon](../../adr/0002-dispatcher-dill-and-compiler-daemon-architecture.md) for development, with the same compiler implementation usable statelessly. No resident test workers.

## One invocation

`src/flutter_test/mod.rs` coordinates **one** Flutter invocation. It owns the project guard, the right to delegate, cancellation, outstanding work, pinned outputs and final outcome. Its private modules return decisions, handles or events; none may independently launch Flutter or exit the CLI. The module names below describe ownership, not a requirement to create a file for every helper.

### 1. Dispatch and admit

- `src/main.rs` retains the ordered test arguments, including unknown options, rather than parsing a single optional file. Preserve global `-C` and verbose handling. `src/commands/mod.rs` finds the project root and keeps the current manifest and lockfile routing. Apply the existing zero-or-one-file contract to `src/dart_test/` only. Keep process exit handling in `main`.
- For Flutter, `flutter_test/lifecycle` takes shared access to the persistent root `.flux-test.lock` before preparation. Use canonical project identity for coordination. `src/package_config.rs` validates the on-disk graph and package locations and returns the reachable closure. Invalid metadata stops **all** paths, including `--flutter`, before probes, hooks or delegation: ``error: Package graph is outdated. Run `flux get` before testing.``
- Only `flux get` repairs metadata. Share the graph serializer between normal writes and `src/warm.rs`, emit `devDependencies`, reject incomplete or old warm entries and move to `flux-warm-2`. Follow [Define package graph compatibility for Flutter tests](tickets/define-test-package-graph-compatibility.md), including regular and dev edges at the root but only regular edges thereafter. Never solve or write a substitute graph during testing.

### 2. Choose the route

`flutter_test/request` retains the original Flutter arguments separately from the direct selection. Strip only Flux controls for delegation. Follow [Design CLI targeting, flags, and reporter UX](tickets/design-cli-and-reporter-ux.md). `src/sdk.rs` locates one launcher via `FLUTTER_ROOT` then `PATH`; a missing launcher is an error. Forced Flutter, a delegation-only release, or an unsupported request needs no direct compiler probe.

For direct candidates, rediscover and deduplicate project-relative suites (default `test/`) and their nearest `flutter_test_config.dart`. Resolve effective flavor, defines, package inputs and bundle requirements. `flutter_test/probe` checks only the required capabilities of that launcher's SDK using a bounded, disposable Flux-owned bootstrap without project suites, configurations or hooks. Cache successful checks by identity, not version range. Follow [Define SDK capability probing and fallback boundaries](tickets/define-sdk-probing-and-fallback.md) and [Map how flutter_tools orchestrates frontend_server and flutter_tester](tickets/map-flutter-tools-orchestration.md).

Delegate once from the project root with the original Flutter arguments in order, inherited streams and child exit status. Do not forward expanded suite paths or Flux controls. Only verbose stderr explains why. Machine output is Flutter's, never a mixture of reporters.

### 3. Prepare in parallel

After admission, overlap two bounded operations. **Do not schedule any suite until both have returned usable, pinned outputs.**

| Owner under `src/flutter_test/` | Input → result |
| --- | --- |
| `compiler` | Selection, configuration mapping, SDK and options → stable generated Test Bootstrap and validated kernel for runnable suites, plus any isolated compile diagnostics. Track compiler URI deltas and validate dependency contents. Restart the compiler after diagnostics. |
| `daemon` | On a compiler miss, coordinate one project owner and at most one resident `frontend_server`. Serialize compilation, not execution. Recheck after waiting; hand off a pinned generation or private output before releasing ownership. CI and `--no-daemon` use the same compilation lock without IPC. |
| `bundle` | Validated graph, SDK and effective inputs → pinned **Test Bundle** and worker environment. Validate hook outputs, native installation and asset assembly independently. Hook code feeds installation; hook data feeds assembly. Include the final native manifest and preserve Windows DLL lookup even on hits. |
| `cache` | Validate content and identity for disk and resident reuse, stage privately, publish complete generations atomically, pin before releasing the index lock and evict only inactive outputs. Keep compiler and IPC waits outside that lock. |

Apply [Design cache layout, invalidation, and flux clean integration](tickets/design-cache-layout-and-invalidation.md), [Design per-project Compiler Daemon lifecycle, IPC, and recovery](tickets/design-compiler-daemon-lifecycle.md) and [Design Rust asset, shader, and native-assets hook pipeline](tickets/design-assets-shaders-and-native-hooks.md). `--no-cache` refreshes both branches from scratch, including stale resident state. A failed refresh cannot displace a valid generation. Never publish work with uncertain inputs. Cache limits must not prevent execution: use private kernels when admission fails for space.

### 4. Run and report

`flutter_test/scheduler` starts the longest previously successful suites first, using path order for ties and unknowns, up to `-j` or `min(available_parallelism, 16)`. `worker` owns one child and its loopback `RemoteListener` connection. Select the suite via `FLUX_TEST_SUITE`, initialize its golden comparator and nearest configuration, and use the same pinned bundle for `--flutter-assets-dir` and `UNIT_TEST_ASSETS`. Apply name filters to cases, not paths.

`reporter` consumes suite and case events, emits compact or expanded output, reports failures immediately and aggregates a Flutter-compatible result, including empty selections and unmatched filters. A failed or uncompiled suite cannot disappear from the final status. Merge successful duration updates only. Keep opt-in execution evidence separate from reporter output; never record raw define values.

### 5. Finish and release

Stop and reap owned children, close connections, join preparation work and finish reporting before releasing the resources they use. Remove invocation-private outputs and release pins, then release the project guard last. Hold it through delegated Flutter exit too. The daemon independently guards queued and active work, not its ten idle minutes.

`commands::clean` uses `lifecycle` to take exclusive root access without waiting **before deleting anything**. Exclude startup, stop an idle daemon and confirm ownership has ended. On contention or unconfirmed shutdown, delete nothing. Otherwise retain existing cleanup, including lockfile removal only with `--all`. Never remove the root guard.

## Failure decisions and races

**The first project build hook or real Test Bootstrap launch closes automatic Flutter Fallback, whichever comes first.** A probe or validated hook cache hit is not a launch. The coordinator must serialize permission to launch with the decision to delegate or cancel. Close the gate before handing control to a side-effecting child, not at its first event. If delegation wins, prevent new launches and drain direct work before starting Flutter. Never run both routes against project code.

| Observation | Coordinator response |
| --- | --- |
| Confirmed unsupported requirement while delegation is safe | Delegate the entire invocation once. After the cutoff, stop with a diagnostic explaining an explicit `flux test --flutter` invocation; never replay automatically. |
| Missing or corrupt build output | Rebuild the affected output once before execution. Surface failed repair. No retry of a failed hook as a cache repair. |
| Daemon unavailable, IPC lost or compiler crashed | Discard uncertain state, recheck publication and recover at most once statelessly before suite execution. This may finish alongside an already started hook; it never reruns preparation. |
| Compiler diagnostic in `test/` | Exclude directly implicated suites or bisect shared helper failures. Compile healthy suites before execution and retain failures. This is isolation, not infrastructure recovery. |
| Fatal compilation (including `lib/` errors), invalid build inputs or failed preparation | Immediately cancel the sibling operation, preserve the initiating error and drain both branches. No worker launch, delegation or retry of ordinary diagnostics. |
| Test failure, isolated worker crash or lost worker protocol | Report the affected suite, continue independent suites and return failure. Never replay, even if no case event arrived. |
| Ctrl+C | Stop admission and scheduling, cancel only this invocation's compiler request and children, including delegated Flutter if running, and drain before releasing guards. No retry or delegation. On client disconnect the daemon retires that request and any interrupted compiler state without disrupting other clients. |

## Rollout and rollback

1. **Ship graph compatibility first.** Prove fresh, locked, offline and warm repair, including a dev-only asset and build hook and a transitive dev-only negative control.
2. **Ship guarded delegation.** Introduce argument preservation, graph admission and cleanup coordination while Flutter remains the default. Update `tests/flutter_test.rs` to supply valid metadata for launcher tests, expect original relative arguments, and separately prove invalid metadata prevents launch. Preserve standalone routing, streams, paths with spaces and nonzero exit status.
3. **Validate stateless direct execution internally.** Exercise preparation, cache, workers, reporting and fallback in development builds. No permanent preview flag or shadow execution on users' projects.
4. **Validate resident execution internally.** Add daemon coordination, incremental reuse, recovery and lifecycle evidence. Exercise both modes independently.
5. **Enable direct execution for eligible requests only after every mandatory gate passes.** Missing evidence or a missed threshold keeps delegation as the production default. Profile the shortfall; do not trade away validation, isolation or test coverage.

For a regression, users can choose `--flutter` on a **new** invocation. A patch release can restore delegation at admission without undoing graph compatibility or cleanup coordination. Neither mechanism switches a running invocation or bypasses graph validation.

## Evidence required to enable the default

The [phase profile](research/garage-app-profiling.md) measured Flutter, not Flux: about 1.3 s overhead on a 1.95 s warm single suite and 28.6 s serialized compilation across 145 suites. Compilation overlapped execution; subtracting it from elapsed time is not a speed prediction.

| Workload | [Throwaway driver](research/garage-app-rust-driver.md), macOS arm64 | Required production result vs `flutter test --no-pub` |
| --- | --- | --- |
| Warm single suite | 4.07× | ≥2× |
| One-line Test Suite edit | 3.69× resident; 1.96× restarted | ≥2× resident |
| One-line transitive `lib/` edit | Not measured | ≥2× resident |
| Complete dashboard | 1.40× warm; 67 and 69 cases matched on their respective revisions | Parity and timing required; speed advisory. Keep the 4.1 s real wait. |
| Warm full project | Not measured | ≥1.25× |
| Cold | 1.50× single; 1.05–1.10× dashboard | Parity and timing required; speed advisory |

The prototype reused a running parent with fixed inputs, used an SDK helper for cold preparation and compared different worker limits. It did not measure fresh CLI startup, production IPC, complete fingerprinting, Rust bundle preparation or other hosts. A deliberate failure matched Flutter; this does not establish general parity.

[Define cross-platform runner checks and benchmark validity](tickets/design-runner-ci-and-benchmarks.md) is the release checklist. Require fake and live SDK checks on macOS, Linux and Windows, current stable on PRs and current plus previous stable for releases. Include the graph and bundle fixtures, hook/worker launch races, cancellation, pinned readers, randomized reliability checks, daemon latency limits and leak checks. Mark hook entry as well as suite registration to detect replay.

Use fresh release CLI processes, isolated disposable copies, alternating pairs, independent median gates and separate equal-worker comparisons. Include all preparation and shutdown costs. Compare selected suites, exit status and the multiset of case names, paths and outcomes with separate Flutter JSON references. Unexpected delegation, wrong compiler mode or missing evidence invalidates the comparison; never silently discard those samples. Retain the required raw artifacts and sanitized summaries. No production benchmark or rollout is part of this handoff.
