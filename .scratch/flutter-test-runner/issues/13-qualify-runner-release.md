# 13: Qualify the runner for release

**What to build:** Produce release evidence for correctness, performance, and lifecycle behavior before changing the default.

**Blocked by:** 12: Gate PRs on Flutter parity across three OSes

**Status:** needs-info

- [ ] Check current and previous stable, run 100 randomized race iterations per OS, and record daemon latency, idle expiry, memory and leak results against the agreed release checklist.
- [ ] Time fresh release CLI invocations on public fixtures and disposable garage-app exports with paired runs, default and equal-worker comparisons, and per-invocation parity.
- [ ] Require ≥2× for warm single-suite repeats and each resident edit workload, and ≥1.25× for warm full-project runs. Cold and dashboard timings are advisory; parity is mandatory. Retain raw evidence and sanitize public summaries.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Comments

Qualification tooling was reviewed and joined at `2221a7120442fabca2a8d26e1d7f89478e3d1457`. On macOS arm64 with Flutter 3.50.4, two scoped live checks and the six-scenario race smoke passed ([final receipts](../../../.superpowers/sdd/spec/13-final-live.CNuUFp/)). Stock stable did not request Dart data assets; the feature-gated hermetic positive case does not satisfy stock parity.

Still required: a passing native current/previous-stable matrix with positive stock hook-data parity, 100 randomized race iterations per OS, release-scale daemon latency, real idle expiry, RSS and leak evidence, and full paired public and controlled private benchmarks meeting parity and speed thresholds. The combined evidence has not qualified a release ([qualification report](../../../.superpowers/sdd/spec/13-report.md)). [14](14-enable-direct-execution.md) remains blocked; production delegates to Flutter.
