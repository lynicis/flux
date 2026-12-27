---
id: prototype-rust-driver
title: Prototype core Rust driver against garage-app
labels:
  - wayfinder:prototype
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - choose-orchestration-architecture
blocks:
  - design-compiler-daemon-lifecycle
  - design-cache-layout-and-invalidation
  - design-runner-ci-and-benchmarks
---

## Question

Build a minimal throwaway prototype implementing the architecture chosen in [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md) and run it against a disposable copy of `garage-app`'s 67 dashboard widget tests (plus a 1-file edit-rerun loop). Verify all 67 tests pass with accurate failure diagnostics, measure cold, warm, and incremental timings against `flutter test --no-pub`, and confirm whether the chosen architecture achieves the ≥2× speedup bar or requires revising the stateless vs daemon decision.

## Resolution

Keep the per-project **Compiler Daemon** for local development and stateless compilation for CI and `--no-daemon`. The [prototype measurements](../research/garage-app-rust-driver.md) showed a 3.69× speedup on single-suite edits with a resident compiler versus 1.96× after restarting it from disk. Warm repeats reached 4.07×. These are [throwaway benchmark](git://show/0c441b4079:docs/wayfinder/flutter-test-runner/prototype/bench.py) results, not end-to-end production CLI timings.

Require ≥2× versus `flutter test --no-pub` for warm single-suite repeats and incremental developer runs. Always run the complete `garage-app` dashboard and verify parity and record timings, but treat its speedup as advisory. Both revisions matched Flutter (67 and 69 passing cases); the deliberate failure also matched and identified the failing assertion. The dashboard's 4.1 s real-time wait alone exceeds the measured warm 2× budget. Do not skip or shorten it.

Validate larger selections separately. [Define cross-platform runner checks and benchmark validity](design-runner-ci-and-benchmarks.md) owns the measurement protocol and larger-workload criteria.
