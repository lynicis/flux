# 12: Gate PRs on Flutter parity across three OSes

**What to build:** Catch runner regressions with hermetic and live SDK checks on macOS, Linux, and Windows.

**Blocked by:** 08: Run suites that use compiled shaders; 10: Run suites that load native libraries; 11: Accelerate edits with the Compiler Daemon

**Status:** resolved

- [ ] Pin current stable for PRs. Compare selected suites, case outcome multisets, configurations, diagnostics and exit status against separate Flutter JSON references.
- [ ] Emit opt-in evidence for execution route, compilation mode, recovery, cache decisions and timings without raw defines. Missing or incorrect execution evidence fails comparisons.
- [ ] Use deterministic fault injection and durable launch markers to verify no replay, pinned readers, cancellation, cleanup safety and stateless recovery.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`a3c0287` completes the PR gate: Flutter 3.50.4 is pinned for macOS, Linux and Windows, with independent Flutter JSON comparisons, opt-in redacted execution evidence and deterministic fault fixtures. The final hermetic gate and scoped macOS live checks passed; the matrix was configured but not run natively outside macOS. Positive hook-data capability is hermetic and feature-gated, not stable Flutter parity. [Evidence](../../../.superpowers/sdd/spec/12-report.md).
