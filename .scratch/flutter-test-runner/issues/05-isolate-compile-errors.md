# 05: Keep healthy suites running after compile errors

**What to build:** Preserve usable results and original diagnostics when only part of a selection fails to compile.

**Blocked by:** 04: Run real Flutter test selections

**Status:** resolved

- [ ] Exclude directly implicated suites and bisect shared test helper errors; compile and run healthy suites while reporting failures in the final status.
- [ ] Application compile errors stop before worker launch. Retire the compiler after diagnostics; do not treat them as infrastructure recovery or Flutter Fallback.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`c75df58` preserves original compile diagnostics and runs healthy suites once when bad suites can be isolated, including shared helpers and attributable generated callbacks. Focused hermetic and macOS live checks covered compiler retirement and confirmed that application errors stop before worker launch without delegation. [Evidence](../../../.superpowers/sdd/spec/05-report.md).
