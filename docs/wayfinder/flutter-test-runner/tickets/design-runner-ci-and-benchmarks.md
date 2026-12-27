---
id: design-runner-ci-and-benchmarks
title: Define cross-platform runner checks and benchmark validity
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - define-sdk-probing-and-fallback
  - prototype-rust-driver
blocks: []
---

## Question

Given [Define SDK capability probing and fallback boundaries](define-sdk-probing-and-fallback.md) and the performance criteria settled in [Prototype core Rust driver against garage-app](prototype-rust-driver.md), what evidence should be required in CI and in `tests/test_benchmark.rs` to establish Flutter parity and a real speedup?

- Which cases belong in hermetic fake-SDK tests on Linux, macOS, and Windows, and which need a live Flutter SDK? Which host and SDK combinations should gate a release?
- How should checks distinguish direct execution, stateless compilation, and Flutter Fallback without changing normal reporter output? How do we verify that an incompatible SDK delegates once, but a failing or crashing Test Suite never gets replayed?
- How should checks cover [cache correctness](design-cache-layout-and-invalidation.md), including same-size edits with restored timestamps, `--no-cache` refresh, corruption, eviction under concurrent reads and cleanup during a run? Include fingerprint validation in end-to-end timings.
- How should checks exercise [Compiler Daemon coordination](design-compiler-daemon-lifecycle.md) across concurrent startup, cancellation, idle shutdown, version changes and lost IPC? Measure connection, readiness and shutdown times against the proposed limits, include IPC in end-to-end timings and record peak and idle resident memory for the daemon and compiler together.
- How should the benchmark verify identical selected tests and outcomes, exclude delegated runs from fast-path results, and measure cold, warm, and incremental runs against `flutter test --no-pub`? How should the public CI fixture and disposable `garage-app` copies exercise the agreed criteria? Which separate workloads and thresholds should assess larger selections?

## Resolution

Gate every PR on correctness. Gate releases on broader SDK coverage, reliability and controlled end-to-end performance. Shared CI timings are advisory. These are acceptance criteria, not results from the [throwaway prototype](../research/garage-app-rust-driver.md).

### Cross-platform checks

Run both layers on Linux, macOS and Windows. Pin exact Flutter versions from the current stable release line for PRs and from both the current and previous stable lines for releases. These pins define test coverage, not [runtime eligibility](define-sdk-probing-and-fallback.md).

- **Hermetic fake SDK:** Exercise discovery, capability probes, argument forwarding, cache and process coordination, and deterministic fault injection without a Flutter installation. Record process launches separately for probes, real Test Bootstraps and delegation.
- **Live SDK:** Use a dedicated public Flutter fixture with unit and widget tests. Exercise compilation, per-suite process isolation, nested `flutter_test_config.dart`, assets, fonts, shaders, native hooks, goldens, defines and flavors. Include overlapping targets, filters, duplicate names, skips, empty selections, deliberate failures and compile-error isolation. Verify diagnostics and configuration side effects as well as outcomes.

### Proof of execution

Write an opt-in machine-readable diagnostic file per invocation, separate from [normal reporter output](design-cli-and-reporter-ux.md). Record direct execution or **Flutter Fallback**, compilation source (validated disk hit, Compiler Daemon or stateless), recovery, cache decisions, selected Test Suites, case outcomes and phase timings. Never record raw define values. Missing evidence, unexpected delegation or the wrong execution mode invalidates the benchmark; never silently discard those samples. Stateless compilation is direct execution, but cannot stand in for a resident edit.

Obtain Flutter's JSON reference separately for each selection and source revision, outside timed project copies. Do not request JSON from Flux: that would trigger Flutter Fallback. Compare selected suites, exit status and the **multiset** of project-relative suite path, full test name and outcome (passed, failed or skipped). Preserve duplicate occurrences; ignore order and duration. Check each measured Flux invocation against its reference. A passing exit code or equal totals alone cannot establish parity.

### Failure and concurrency checks

Use launch records and durable side-effect markers at project build hook entry, configuration and suite registration. Detect replay even when a worker exits before reporting its first case. Exercise both orderings of a race between a launch and a delegation decision under [Finalize the Flutter test runner architecture and rollout](finalize-runner-architecture.md).

| Injected condition | Required observation |
| --- | --- |
| Incompatible SDK or unsupported invocation detected before any project build hook or real Test Bootstrap launch | Delegate the whole invocation exactly once. Preserve arguments, streams and exit status. |
| Unsupported requirement detected after a project build hook starts | Report the incompatibility and explicit `--flutter` option. No automatic delegation, hook replay or suite launch. |
| Fatal error in one preparation branch | Cancel and drain the other branch; preserve the initiating diagnostic. No suite launch or delegation. |
| Daemon startup failure, lost IPC or compiler crash | Discard uncertain state, recheck published output and recover at most once without the daemon before execution. Surface failed recovery. |
| Missing, truncated or corrupt cached output | Rebuild once before execution. A failed refresh must not replace a valid generation. |
| Ordinary compiler diagnostic | No infrastructure retry or delegation. Isolate errors under `test/`; fail fast for `lib/` errors. |
| Test failure, worker crash or protocol loss after launch | Report the failure or crash. Never replay a started suite or delegate. |
| Ctrl+C or client disconnect | Cancel only that invocation, retire interrupted state and leave other callers running. No retry. |

Exercise [cache correctness](design-cache-layout-and-invalidation.md) with equal-size edits and restored timestamps on disk and resident paths. Check that `--no-cache` refreshes kernels and bundles, including a stateless refresh followed by resident reuse. Force eviction with pinned readers and verify private execution when the budget cannot admit another kernel. `flux clean` must refuse without deleting anything during preparation, compilation, execution or delegation, and stop an idle daemon before deletion.

Use deterministic barriers on PRs. Before release, also run **100 randomized iterations per OS**, retaining seeds. Race startup, identical and distinct misses, concurrent readers and eviction, cancellation, version replacement, idle shutdown and cleanup. Require one daemon owner, no redundant compilation of identical cacheable concurrent misses, no deadlocks, orphaned processes, partial publications or deleted active generations. Independent workers must still be able to overlap.

### Release benchmark

Use the public fixture for reproducible CI comparisons. Run the [profiled workloads](../research/garage-app-profiling.md) on a controlled reference machine using separate disposable `garage-app` exports for Flutter and Flux at the same pinned revision. Never edit the original checkout. Compare a release build of `flux test` with `flutter test --no-pub` on the same SDK. Require parity for every workload, including advisory rows.

| Workload | Release criterion at default concurrency |
| --- | --- |
| `vehicle_header_test.dart`, warm repeat | ≥2× |
| Same selection, one-line Test Suite edit with resident compiler | ≥2× |
| Same selection, one-line transitive `lib/` edit with resident compiler | ≥2× |
| Complete `dashboard/widgets/` (12 suites), including the real-time wait | Record timings; speedup advisory |
| Complete `test/` (145 suites at `8bb755f7f1e`), warm | ≥1.25× |
| Cold runs | Record timings; speedup advisory |

- Gate each row independently on the ratio of Flutter median to Flux median. Report default versus default and a separate equal-worker-count comparison. Report developer and stateless CI modes separately; the incremental gates apply only to developer mode.
- Use normal reporters. Time each fresh CLI process from spawn through exit, including capability checks, fingerprint validation, bundle preparation, IPC, compilation and worker shutdown. Exclude dependency installation, fixture setup and applying edits. Retain raw samples, medians and p95.
- Alternate Flutter-first and Flux-first pairs. For warm and incremental runs, discard one warmup pair, then measure **10 pairs per workload**. Alternate two valid revisions on every edit with distinguishable expected behavior, so a stale kernel cannot pass. For cold runs measure **three fresh pairs** without project build outputs or a running Compiler Daemon; keep SDK and package caches populated.

### Daemon limits and release evidence

On controlled hosts collect at least **100 observations per operation per OS**. Require p95 ≤500 ms to connect to an existing daemon, ≤3 s from spawn to readiness and ≤3 s for graceful idle shutdown. Count timeouts, not just successful requests. Do not include compilation or queue time in these [lifecycle limits](design-compiler-daemon-lifecycle.md). Verify 10-minute idle expiry with a controlled clock in CI and a real elapsed-time smoke test before release.

Record combined peak and idle resident memory for the Compiler Daemon and `frontend_server`, including after 100 incremental edits and repeated selection changes. Confirmed leaks and orphaned processes block release. Memory totals remain advisory until representative measurements support a budget.

Retain a machine-readable artifact and Markdown summary per release: Flux commit, Flutter/Dart versions, host OS, architecture and hardware, fixture revisions, selections, concurrency, execution modes, raw timings, medians, p95, speedups, parity results, fallback counts, lifecycle timings and memory. Publish only sanitized summaries of private workloads; omit private source, absolute paths and individual `garage-app` test details.
